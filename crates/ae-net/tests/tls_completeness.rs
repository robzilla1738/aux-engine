#![forbid(unsafe_code)]

//! End-to-end integration tests for `NET-12` TLS completeness:
//! - Local `badssl`-style certificate fixture matrix (valid chain, SAN wildcard,
//!   wrong host, expired, not-yet-valid, self-signed, untrusted root, weak RSA
//!   1024-bit, weak SHA-1, `CRLite` revoked, CT missing SCT, CT valid 2-operator
//!   precertificate SCTs, mutual TLS client certificate, explicit per-origin
//!   user exceptions & non-overridable HSTS/revoked interstitials).
//! - Live loopback Chrome 160 rejection comparison for invalid certificate cases
//!   when `$AUX_CORPORA_DIR` pinned Chrome is present.
//! - Real TLS 1.3 ECH handshake accepted by a local ECH-capable TLS 1.3 server
//!   (verifying outer SNI hides inner SNI, HPKE opens `ClientHelloInner`,
//!   transcript-bound `accept_confirmation` yields `EchStatus::Accepted`, and
//!   HTTP/1.1 `200 OK` completes) plus wrong-key/rejected ECH rejection.
//! - Partition-isolated TLS session store: live in-process TLS 1.3 resumption +
//!   persisted `NamedGroup` KX hint round-trip and partition isolation.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ae_base::StoragePartitionId;
use ae_net::dns::SvcbRecord;
use ae_net::tls::{
    ALPN_HTTP11, AuxTlsError, CertErrorCode, CertificateExceptionStore, ClientCertificate,
    CrliteFilter, CrlitePolicy, CtError, CtLog, CtLogList, CtPolicy, CtSignatureAlgorithm,
    EchPolicy, OriginClientCertResolver, PartitionedClientSessionStore, RevocationStatus,
    TlsOptions, certificate_interstitial, certificate_sha256, classify_tls_error,
    client_config_with_options, ech_config_from_https_records, server_name,
    verify_certificate_transparency, verify_ech_accepted,
};
use aws_lc_rs::aead::{Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement::{EphemeralPrivateKey, UnparsedPublicKey as DhPublicKey, X25519};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::hkdf::{HKDF_SHA256, Prk, Salt};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::client::{ClientSessionStore as _, EchStatus};
use rustls::crypto::aws_lc_rs::hpke::DH_KEM_X25519_HKDF_SHA256_AES_128;
use rustls::crypto::hpke::{EncapsulatedSecret, Hpke as _};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct CertFixtureDir {
    path: PathBuf,
    ca_cert_der: CertificateDer<'static>,
    ca_dir: PathBuf,
    ca_cnf: PathBuf,
}

impl CertFixtureDir {
    fn new(tag: &str) -> TestResult<Self> {
        Self::new_with_cn(tag, "Aux NET-12 Test Root CA")
    }

    fn new_with_cn(tag: &str, cn: &str) -> TestResult<Self> {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("aux-net12-{tag}-{}-{id}", std::process::id()));
        let ca_dir = path.join("ca");
        fs::create_dir_all(ca_dir.join("newcerts"))?;
        fs::write(ca_dir.join("index.txt"), "")?;
        fs::write(ca_dir.join("serial"), "1001\n")?;

        let ca_key = ca_dir.join("ca.key");
        let ca_crt = ca_dir.join("ca.crt");
        let req_cnf = ca_dir.join("req.cnf");
        fs::write(
            &req_cnf,
            self_signed_config(
                cn,
                "basicConstraints=critical,CA:TRUE\nsubjectKeyIdentifier=hash\n\
                 authorityKeyIdentifier=keyid:always\n",
            ),
        )?;
        run_openssl(&[
            "req",
            "-config",
            path_str(&req_cnf)?,
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            path_str(&ca_key)?,
            "-out",
            path_str(&ca_crt)?,
            "-days",
            "365",
        ])?;
        let ca_cnf = ca_dir.join("ca.cnf");
        let cnf = format!(
            "[ca]\ndefault_ca = ca_def\n[ca_def]\ndir = {}\ndatabase = $dir/index.txt\n\
             new_certs_dir = $dir/newcerts\ncertificate = $dir/ca.crt\nprivate_key = $dir/ca.key\n\
             serial = $dir/serial\ndefault_md = sha256\npolicy = pol\nunique_subject = no\n\
             [pol]\ncommonName = supplied\n",
            path_str(&ca_dir)?
        );
        fs::write(&ca_cnf, cnf)?;
        let ca_cert_der = CertificateDer::from_pem_slice(&fs::read(&ca_crt)?)?;
        Ok(Self {
            path,
            ca_cert_der,
            ca_dir,
            ca_cnf,
        })
    }

    fn root_store(&self) -> TestResult<RootCertStore> {
        let mut roots = RootCertStore::empty();
        roots.add(self.ca_cert_der.clone())?;
        Ok(roots)
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_signed(
        &self,
        name: &str,
        key_args: &[&str],
        cn: &str,
        ext_body: &str,
        serial_hex: Option<&str>,
        dates: Option<(&str, &str)>,
        md: &str,
    ) -> TestResult<(
        CertificateDer<'static>,
        Vec<u8>,
        PrivateKeyDer<'static>,
        Vec<u8>,
    )> {
        if let Some(serial) = serial_hex {
            fs::write(self.ca_dir.join("index.txt"), "")?;
            fs::write(self.ca_dir.join("serial"), format!("{serial}\n"))?;
        }
        let key_path = self.path.join(format!("{name}.key"));
        let csr_path = self.path.join(format!("{name}.csr"));
        let ext_path = self.path.join(format!("{name}.ext"));
        let crt_path = self.path.join(format!("{name}.crt"));
        if !key_path.exists() {
            let mut req_args = vec!["req", "-newkey"];
            req_args.extend_from_slice(key_args);
            req_args.extend_from_slice(&[
                "-nodes",
                "-keyout",
                path_str(&key_path)?,
                "-out",
                path_str(&csr_path)?,
                "-subj",
            ]);
            let subj = format!("/CN={cn}");
            req_args.push(&subj);
            run_openssl(&req_args)?;
        }
        fs::write(&ext_path, ext_body)?;
        let mut args = vec![
            "ca".to_owned(),
            "-batch".to_owned(),
            "-config".to_owned(),
            path_str(&self.ca_cnf)?.to_owned(),
            "-md".to_owned(),
            md.to_owned(),
            "-extfile".to_owned(),
            path_str(&ext_path)?.to_owned(),
            "-in".to_owned(),
            path_str(&csr_path)?.to_owned(),
            "-out".to_owned(),
            path_str(&crt_path)?.to_owned(),
            "-notext".to_owned(),
        ];
        if let Some((start, end)) = dates {
            args.extend([
                "-startdate".to_owned(),
                start.to_owned(),
                "-enddate".to_owned(),
                end.to_owned(),
            ]);
        } else {
            args.extend(["-days".to_owned(), "30".to_owned()]);
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_openssl(&arg_refs)?;
        let cert_pem = fs::read(&crt_path)?;
        let key_pem = fs::read(&key_path)?;
        let cert_der = CertificateDer::from_pem_slice(&cert_pem)?;
        let key_der = PrivateKeyDer::from_pem_slice(&key_pem)?;
        Ok((cert_der, cert_pem, key_der, key_pem))
    }

    fn make_self_signed(
        &self,
        name: &str,
        cn: &str,
        san: &str,
    ) -> TestResult<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
        let key_path = self.path.join(format!("{name}.key"));
        let crt_path = self.path.join(format!("{name}.crt"));
        let cnf_path = self.path.join(format!("{name}.cnf"));
        fs::write(
            &cnf_path,
            self_signed_config(
                cn,
                &format!("basicConstraints=CA:FALSE\nsubjectAltName={san}\n"),
            ),
        )?;
        run_openssl(&[
            "req",
            "-config",
            path_str(&cnf_path)?,
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            path_str(&key_path)?,
            "-out",
            path_str(&crt_path)?,
            "-days",
            "30",
        ])?;
        let cert_der = CertificateDer::from_pem_slice(&fs::read(&crt_path)?)?;
        let key_der = PrivateKeyDer::from_pem_slice(&fs::read(&key_path)?)?;
        Ok((cert_der, key_der))
    }
}

impl Drop for CertFixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A complete `openssl req -x509` configuration naming `cn` and carrying
/// exactly `extensions`. Without one, `openssl` reads the machine's own
/// configuration file, whose default extensions differ between versions and
/// can repeat one given here.
fn self_signed_config(cn: &str, extensions: &str) -> String {
    format!(
        "[req]\ndistinguished_name = dn\nx509_extensions = ext\nprompt = no\n\
         [dn]\nCN = {cn}\n[ext]\n{extensions}"
    )
}

fn path_str(path: &Path) -> TestResult<&str> {
    path.to_str()
        .ok_or_else(|| std::io::Error::other("non-UTF8 temp path").into())
}

fn run_openssl(args: &[&str]) -> TestResult<()> {
    let out = Command::new("openssl").args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "openssl {:?} failed ({}): {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest(&SHA256, data).as_ref());
    out
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02X}");
    }
    out
}

fn der_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(u8::try_from(len).unwrap_or(0));
    } else {
        out.push(0x82);
        out.push(u8::try_from(len >> 8).unwrap_or(0));
        out.push(u8::try_from(len & 0xFF).unwrap_or(0));
    }
}

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.push(tag);
    der_len(body.len(), &mut out);
    out.extend_from_slice(body);
    out
}

type RawDer<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

/// Extracts `(tbs_bytes, serial_bytes, spki_bytes)` from a DER X.509 certificate.
fn extract_cert_parts(der: &[u8]) -> TestResult<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    fn read(input: &[u8]) -> TestResult<RawDer<'_>> {
        let (&tag, after) = input.split_first().ok_or("truncated tag")?;
        let (&l0, after) = after.split_first().ok_or("truncated len")?;
        let (len, content_start) = if l0 < 0x80 {
            (usize::from(l0), after)
        } else {
            let n = usize::from(l0 & 0x7F);
            if after.len() < n {
                return Err("truncated long len".into());
            }
            let mut val = 0usize;
            for &b in &after[..n] {
                val = (val << 8) | usize::from(b);
            }
            (val, &after[n..])
        };
        if content_start.len() < len {
            return Err("truncated body".into());
        }
        let header = input.len() - content_start.len();
        Ok((
            tag,
            &content_start[..len],
            &input[..header + len],
            &content_start[len..],
        ))
    }
    let (_, cert_body, _, _) = read(der)?;
    let (_, tbs_body, tbs_full, _) = read(cert_body)?;
    let (tag0, _, _, after0) = read(tbs_body)?;
    let cur = if tag0 == 0xA0 { after0 } else { tbs_body };
    let (_, serial_raw, _, cur) = read(cur)?;
    let serial = if serial_raw.len() > 1 && serial_raw[0] == 0 {
        serial_raw[1..].to_vec()
    } else {
        serial_raw.to_vec()
    };
    let (_, _, _, cur) = read(cur)?; // sigAlg
    let (_, _, _, cur) = read(cur)?; // issuer
    let (_, _, _, cur) = read(cur)?; // validity
    let (_, _, _, cur) = read(cur)?; // subject
    let (_, _, spki_full, _) = read(cur)?;
    Ok((tbs_full.to_vec(), serial, spki_full.to_vec()))
}

fn spawn_https_once(
    server_cfg: Arc<ServerConfig>,
) -> TestResult<(std::net::SocketAddr, thread::JoinHandle<Result<(), String>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let handle = thread::spawn(move || -> Result<(), String> {
        let Ok((stream, _)) = listener.accept() else {
            return Ok(());
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let conn = ServerConnection::new(server_cfg).map_err(|e| e.to_string())?;
        let mut tls = StreamOwned::new(conn, stream);
        while tls.conn.is_handshaking() {
            if tls.conn.complete_io(&mut tls.sock).is_err() {
                return Ok(());
            }
        }
        let mut req_buf = [0u8; 2048];
        let _ = tls.read(&mut req_buf);
        let resp =
            b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nAUX_TLS_OK!!\n";
        let _ = tls.write_all(resp);
        let _ = tls.flush();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Ok(())
    });
    Ok((addr, handle))
}

fn attempt_tls_get(
    addr: std::net::SocketAddr,
    host: &str,
    client_cfg: Arc<rustls::ClientConfig>,
) -> Result<(String, EchStatus), AuxTlsError> {
    let stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| AuxTlsError::Handshake(e.to_string()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let name = server_name(host)?;
    let conn = ClientConnection::new(client_cfg, name).map_err(AuxTlsError::Rustls)?;
    let mut tls = StreamOwned::new(conn, stream);
    while tls.conn.is_handshaking() {
        tls.conn.complete_io(&mut tls.sock).map_err(|e| {
            let msg = e.to_string();
            if let Some(rustls_err) = e
                .into_inner()
                .and_then(|inner| inner.downcast::<rustls::Error>().ok())
            {
                AuxTlsError::Rustls(*rustls_err)
            } else {
                AuxTlsError::Handshake(msg)
            }
        })?;
    }
    let ech_status = tls.conn.ech_status();
    tls.write_all(
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .map_err(|e| AuxTlsError::Handshake(e.to_string()))?;
    tls.flush()
        .map_err(|e| AuxTlsError::Handshake(e.to_string()))?;
    let mut body = String::new();
    tls.read_to_string(&mut body)
        .map_err(|e| AuxTlsError::Handshake(e.to_string()))?;
    if body.is_empty() {
        return Err(AuxTlsError::Handshake("empty TLS response".to_owned()));
    }
    Ok((body, ech_status))
}

fn server_cfg_for(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> TestResult<Arc<ServerConfig>> {
    let mut cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Ok(Arc::new(cfg))
}

#[test]
#[allow(clippy::too_many_lines)]
fn badssl_certificate_matrix_enforces_every_case_and_exceptions() -> TestResult {
    let fx = CertFixtureDir::new("matrix")?;
    let other_fx = CertFixtureDir::new_with_cn("other", "Aux NET-12 Untrusted Root CA")?;
    let roots = fx.root_store()?;
    let ca_chain = |leaf: CertificateDer<'static>| vec![leaf, fx.ca_cert_der.clone()];
    let san_local = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n";

    // 1. Valid chain.
    let (valid_leaf, _, valid_key, _) = fx.issue_signed(
        "valid",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(ca_chain(valid_leaf.clone()), valid_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let (resp, _) = attempt_tls_get(addr, "localhost", cfg)?;
    assert!(resp.contains("AUX_TLS_OK!!"));
    let _ = srv.join();

    // 2. Valid wildcard SAN (`*.local.test` matches `sub.local.test`).
    let (wc_leaf, _, wc_key, _) = fx.issue_signed(
        "wildcard",
        &["rsa:2048"],
        "*.local.test",
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:*.local.test\n",
        None,
        None,
        "sha256",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(ca_chain(wc_leaf), wc_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let (resp, _) = attempt_tls_get(addr, "sub.local.test", cfg)?;
    assert!(resp.contains("AUX_TLS_OK!!"));
    let _ = srv.join();

    // 3. Wrong host.
    let (badhost_leaf, _, badhost_key, _) = fx.issue_signed(
        "wronghost",
        &["rsa:2048"],
        "other.example",
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:other.example\n",
        None,
        None,
        "sha256",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(ca_chain(badhost_leaf), badhost_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("wrong-host must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::WrongHost);
    let _ = srv.join();

    // 4. Expired certificate + explicit per-origin exception + HSTS block.
    let (exp_leaf, _, exp_key, _) = fx.issue_signed(
        "expired",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        Some(("20200101000000Z", "20210101000000Z")),
        "sha256",
    )?;
    let exp_fp = certificate_sha256(exp_leaf.as_ref());
    let (addr, srv) = spawn_https_once(server_cfg_for(
        ca_chain(exp_leaf.clone()),
        exp_key.clone_key(),
    )?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("expired cert must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::Expired);
    let html = certificate_interstitial(
        "localhost",
        addr.port(),
        &rerr,
        Some(exp_leaf.as_ref()),
        false,
    )
    .render_html();
    assert!(html.contains("ERR_CERT_DATE_EXPIRED"));
    assert!(html.contains("explicitly add a single-certificate exception"));
    let hsts_interstitial = certificate_interstitial(
        "localhost",
        addr.port(),
        &rerr,
        Some(exp_leaf.as_ref()),
        true,
    );
    assert!(!hsts_interstitial.allow_proceed);
    assert!(hsts_interstitial.render_html().contains("HSTS"));
    let _ = srv.join();

    // Grant exact exception on non-HSTS origin, persist & reload, verify accepted only for that cert/port.
    let store = CertificateExceptionStore::new();
    let part = StoragePartitionId::new(7);
    assert!(
        store
            .grant_exception(
                part,
                "*.localhost",
                addr.port(),
                exp_fp,
                CertErrorCode::Expired,
                false,
                now_unix() + 3600,
            )
            .is_err()
    );
    assert!(
        store
            .grant_exception(
                part,
                "localhost",
                addr.port(),
                exp_fp,
                CertErrorCode::Expired,
                true,
                now_unix() + 3600,
            )
            .is_err()
    );
    assert!(
        store
            .grant_exception(
                part,
                "localhost",
                addr.port(),
                exp_fp,
                CertErrorCode::Revoked,
                false,
                now_unix() + 3600,
            )
            .is_err()
    );
    let (addr_exc, srv) = spawn_https_once(server_cfg_for(ca_chain(exp_leaf), exp_key)?)?;
    store.grant_exception(
        part,
        "localhost",
        addr_exc.port(),
        exp_fp,
        CertErrorCode::Expired,
        false,
        now_unix() + 3600,
    )?;
    let exc_path = fx.path.join("exceptions.bin");
    store.save_to_path(&exc_path, now_unix())?;
    let reloaded = CertificateExceptionStore::load_from_path(&exc_path, now_unix())?;
    let cfg_exc = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        partition: part,
        port: addr_exc.port(),
        hsts_active: false,
        roots: Some(roots.clone()),
        exceptions: Some(reloaded.clone()),
        ..TlsOptions::default()
    })?);
    let (resp, _) = attempt_tls_get(addr_exc, "localhost", cfg_exc)?;
    assert!(resp.contains("AUX_TLS_OK!!"));
    let _ = srv.join();

    // 5. Not yet valid.
    let (nyv_leaf, _, nyv_key, _) = fx.issue_signed(
        "notyetvalid",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        Some(("20350101000000Z", "20360101000000Z")),
        "sha256",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(ca_chain(nyv_leaf), nyv_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("not-yet-valid must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::NotYetValid);
    let _ = srv.join();

    // 6. Self-signed.
    let (ss_leaf, ss_key) =
        fx.make_self_signed("selfsigned", "localhost", "DNS:localhost,IP:127.0.0.1")?;
    let (addr, srv) = spawn_https_once(server_cfg_for(vec![ss_leaf], ss_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("self-signed must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::SelfSigned);
    let _ = srv.join();

    // 7. Untrusted root.
    let (ut_leaf, _, ut_key, _) = other_fx.issue_signed(
        "untrusted",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(
        vec![ut_leaf, other_fx.ca_cert_der.clone()],
        ut_key,
    )?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("untrusted-root must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::UntrustedRoot);
    let _ = srv.join();

    // 8. Weak RSA-1024 key (verified directly via AuxServerCertVerifier because
    //    aws-lc-rs's ServerConfig refuses to load < 2048-bit RSA server keys).
    let (w1024_leaf, _, _w1024_key, _) = fx.issue_signed(
        "rsa1024",
        &["rsa:1024"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let verifier =
        ae_net::tls::AuxServerCertVerifier::new(ae_net::tls::webpki_verifier(roots.clone())?);
    let rerr = rustls::client::danger::ServerCertVerifier::verify_server_cert(
        &verifier,
        &w1024_leaf,
        std::slice::from_ref(&fx.ca_cert_der),
        &server_name("localhost")?,
        &[],
        rustls::pki_types::UnixTime::now(),
    )
    .err()
    .ok_or("rsa-1024 must fail")?;
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::WeakKeyOrSignature);

    // 9. Weak SHA-1 signature.
    let (sha1_leaf, _, sha1_key, _) = fx.issue_signed(
        "sha1",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha1",
    )?;
    let (addr, srv) = spawn_https_once(server_cfg_for(ca_chain(sha1_leaf), sha1_key)?)?;
    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg)
        .err()
        .ok_or("sha1 cert must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::WeakKeyOrSignature);
    let _ = srv.join();

    // 10. CRLite revoked (non-overridable) + binary encode/decode round-trip.
    let (_, valid_serial, _) = extract_cert_parts(valid_leaf.as_ref())?;
    let (_, _, ca_spki_real) = extract_cert_parts(fx.ca_cert_der.as_ref())?;
    let issuer_hash = sha256(&ca_spki_real);
    let filter = CrliteFilter::build(
        now_unix(),
        3600,
        vec![issuer_hash],
        &[(issuer_hash, &valid_serial)],
        &[(issuer_hash, &[0x99, 0x88])],
    );
    let decoded_filter = CrliteFilter::decode(&filter.encode())?;
    assert_eq!(
        decoded_filter.check(&issuer_hash, &valid_serial, now_unix()),
        RevocationStatus::Revoked
    );
    assert_eq!(
        decoded_filter.check(&issuer_hash, &[0x99, 0x88], now_unix()),
        RevocationStatus::Valid
    );
    let valid_key_pem = fs::read(fx.path.join("valid.key"))?;
    let (addr_rev, srv_rev) = spawn_https_once(server_cfg_for(
        ca_chain(valid_leaf),
        PrivateKeyDer::from_pem_slice(&valid_key_pem)?,
    )?)?;
    let cfg_rev = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots),
        crlite: Some(Arc::new(decoded_filter)),
        crlite_policy: CrlitePolicy::RequireCovered,
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr_rev, "localhost", cfg_rev)
        .err()
        .ok_or("revoked cert must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::Revoked);
    let _ = srv_rev.join();
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn certificate_transparency_rejects_missing_and_accepts_two_operator_scts() -> TestResult {
    let fx = CertFixtureDir::new("ct")?;
    let roots = fx.root_store()?;
    let san_local = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n";
    let fixed_dates = ("20261201000000Z", "20270301000000Z"); // 90 days -> 2 SCTs required.

    // Generate two distinct ECDSA P-256 CT log operators.
    let rng = SystemRandom::new();
    let log1_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)?;
    let log2_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)?;
    let log1_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, log1_pkcs8.as_ref())?;
    let log2_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, log2_pkcs8.as_ref())?;
    let log1_spki = build_p256_spki(log1_kp.public_key().as_ref());
    let log2_spki = build_p256_spki(log2_kp.public_key().as_ref());
    let ct_logs = CtLogList::new(vec![
        CtLog::from_spki(
            "op-alpha",
            &log1_spki,
            log1_kp.public_key().as_ref().to_vec(),
            CtSignatureAlgorithm::EcdsaP256Sha256,
        ),
        CtLog::from_spki(
            "op-beta",
            &log2_spki,
            log2_kp.public_key().as_ref().to_vec(),
            CtSignatureAlgorithm::EcdsaP256Sha256,
        ),
    ]);

    // Step 1: Issue precertificate without SCT ext to capture exact TBSCertificate bytes.
    let (precert_der, _, leaf_key, _) = fx.issue_signed(
        "ctleaf",
        &["rsa:2048"],
        "localhost",
        san_local,
        Some("3001"),
        Some(fixed_dates),
        "sha256",
    )?;
    let (precert_tbs, _, _) = extract_cert_parts(precert_der.as_ref())?;
    let (_, _, ca_spki) = extract_cert_parts(fx.ca_cert_der.as_ref())?;
    let issuer_hash = sha256(&ca_spki);

    // Missing SCTs must fail when CT is enforced.
    let (addr, srv) = spawn_https_once(server_cfg_for(
        vec![precert_der, fx.ca_cert_der.clone()],
        leaf_key.clone_key(),
    )?)?;
    let cfg_no_sct = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ct: CtPolicy::Enforce {
            logs: ct_logs.clone(),
            min_distinct_operators: 2,
        },
        ..TlsOptions::default()
    })?);
    let err = attempt_tls_get(addr, "localhost", cfg_no_sct)
        .err()
        .ok_or("missing SCT must fail")?;
    let AuxTlsError::Rustls(rerr) = err else {
        return Err(format!("expected rustls error, got {err:?}").into());
    };
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::MissingSct);
    let _ = srv.join();

    // Step 2: Sign exact precertificate TBSCertificate with both CT logs and embed SCT list.
    let ts_ms = now_unix() * 1000;
    let sct1 = sign_precert_sct(
        &log1_kp,
        &log1_spki,
        ts_ms,
        &issuer_hash,
        &precert_tbs,
        &rng,
    )?;
    let sct2 = sign_precert_sct(
        &log2_kp,
        &log2_spki,
        ts_ms,
        &issuer_hash,
        &precert_tbs,
        &rng,
    )?;
    let mut list_body = Vec::new();
    for sct in [&sct1, &sct2] {
        list_body.extend_from_slice(&u16::try_from(sct.len()).unwrap_or(0).to_be_bytes());
        list_body.extend_from_slice(sct);
    }
    let mut sct_list = Vec::with_capacity(list_body.len() + 2);
    sct_list.extend_from_slice(&u16::try_from(list_body.len()).unwrap_or(0).to_be_bytes());
    sct_list.extend_from_slice(&list_body);
    let ext_der = der_tlv(0x04, &sct_list);
    let ext_with_ct = format!(
        "{san_local}1.3.6.1.4.1.11129.2.4.2=DER:{}\n",
        to_hex(&ext_der)
    );
    let (ct_leaf_der, _, _, _) = fx.issue_signed(
        "ctleaf",
        &["rsa:2048"],
        "localhost",
        &ext_with_ct,
        Some("3001"),
        Some(fixed_dates),
        "sha256",
    )?;
    // Reject future SCT timestamp (`sct.timestamp_ms > now_ms`).
    let future_err = verify_certificate_transparency(
        ct_leaf_der.as_ref(),
        Some(fx.ca_cert_der.as_ref()),
        None,
        &ct_logs,
        2,
        now_unix().saturating_sub(10),
    );
    assert!(matches!(
        future_err,
        Err(CtError::InsufficientScts { valid_scts: 0, .. })
    ));
    let (addr, srv) = spawn_https_once(server_cfg_for(
        vec![ct_leaf_der, fx.ca_cert_der.clone()],
        leaf_key,
    )?)?;
    let cfg_ok = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots),
        ct: CtPolicy::Enforce {
            logs: ct_logs,
            min_distinct_operators: 2,
        },
        ..TlsOptions::default()
    })?);
    let (resp, _) = attempt_tls_get(addr, "localhost", cfg_ok)?;
    assert!(resp.contains("AUX_TLS_OK!!"));
    let _ = srv.join();
    Ok(())
}

fn build_p256_spki(uncompressed_point: &[u8]) -> Vec<u8> {
    let alg = der_tlv(
        0x30,
        &[
            der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]),
            der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
        ]
        .concat(),
    );
    let mut bit_body = Vec::with_capacity(1 + uncompressed_point.len());
    bit_body.push(0);
    bit_body.extend_from_slice(uncompressed_point);
    der_tlv(0x30, &[alg, der_tlv(0x03, &bit_body)].concat())
}

fn sign_precert_sct(
    kp: &EcdsaKeyPair,
    spki_der: &[u8],
    timestamp_ms: u64,
    issuer_hash: &[u8; 32],
    precert_tbs: &[u8],
    rng: &SystemRandom,
) -> TestResult<Vec<u8>> {
    let mut input = Vec::with_capacity(64 + precert_tbs.len());
    input.push(0); // v1
    input.push(0); // certificate_timestamp
    input.extend_from_slice(&timestamp_ms.to_be_bytes());
    input.extend_from_slice(&1u16.to_be_bytes()); // precert_entry
    input.extend_from_slice(issuer_hash);
    let len = u32::try_from(precert_tbs.len()).unwrap_or(0);
    input.push(u8::try_from((len >> 16) & 0xFF).unwrap_or(0));
    input.push(u8::try_from((len >> 8) & 0xFF).unwrap_or(0));
    input.push(u8::try_from(len & 0xFF).unwrap_or(0));
    input.extend_from_slice(precert_tbs);
    input.extend_from_slice(&0u16.to_be_bytes()); // extensions len
    let sig = kp.sign(rng, &input)?;
    let log_id = sha256(spki_der);
    let mut sct = Vec::with_capacity(47 + sig.as_ref().len());
    sct.push(0); // v1
    sct.extend_from_slice(&log_id);
    sct.extend_from_slice(&timestamp_ms.to_be_bytes());
    sct.extend_from_slice(&0u16.to_be_bytes()); // extensions len
    sct.push(4); // sha256
    sct.push(3); // ecdsa
    sct.extend_from_slice(&u16::try_from(sig.as_ref().len()).unwrap_or(0).to_be_bytes());
    sct.extend_from_slice(sig.as_ref());
    Ok(sct)
}

#[test]
fn mutual_tls_client_cert_and_session_ticket_store_work_end_to_end() -> TestResult {
    let fx = CertFixtureDir::new("mtls")?;
    let roots = fx.root_store()?;
    let san_local = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n";
    let (srv_leaf, _, srv_key, _) = fx.issue_signed(
        "srv",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let (_, cli_pem, _, cli_key_pem) = fx.issue_signed(
        "cli",
        &["rsa:2048"],
        "aux-client",
        "basicConstraints=CA:FALSE\nextendedKeyUsage=clientAuth\n",
        None,
        None,
        "sha256",
    )?;
    let client_verifier =
        rustls::server::WebPkiClientVerifier::builder(Arc::new(roots.clone())).build()?;
    let mut server_cfg = ServerConfig::builder()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(
            vec![srv_leaf.clone(), fx.ca_cert_der.clone()],
            srv_key.clone_key(),
        )?;
    server_cfg.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    let server_cfg = Arc::new(server_cfg);

    // Without client cert -> rejected.
    let (addr, srv) = spawn_https_once(Arc::clone(&server_cfg))?;
    let cfg_no_cli = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ..TlsOptions::default()
    })?);
    assert!(attempt_tls_get(addr, "localhost", cfg_no_cli).is_err());
    let _ = srv.join();

    // With client cert + shared partition session store -> accepts & stores TLS 1.3 tickets.
    let store = PartitionedClientSessionStore::new("part-1:https://localhost");
    let client_cert = ClientCertificate::from_pem(&cli_pem, &cli_key_pem)?;
    let cfg_cli = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots),
        client_cert: Some(Arc::new(OriginClientCertResolver::new(&client_cert))),
        session_store: Some(store.clone()),
        ..TlsOptions::default()
    })?);
    let (addr1, srv1) = spawn_https_once(Arc::clone(&server_cfg))?;
    let (resp1, _) = attempt_tls_get(addr1, "localhost", Arc::clone(&cfg_cli))?;
    assert!(resp1.contains("AUX_TLS_OK!!"));
    let _ = srv1.join();
    assert!(store.tls13_tickets_stored() >= 1);

    // Second connection consumes the stored TLS 1.3 ticket!
    let (addr2, srv2) = spawn_https_once(server_cfg)?;
    let (resp2, _) = attempt_tls_get(addr2, "localhost", cfg_cli)?;
    assert!(resp2.contains("AUX_TLS_OK!!"));
    let _ = srv2.join();
    assert!(store.tls13_tickets_taken() >= 1);

    // Persist KX hints to disk and enforce partition isolation on reload.
    let host_name = server_name("localhost")?;
    store.set_kx_hint(host_name.clone(), rustls::NamedGroup::X25519);
    let store_path = fx.path.join("tls-sessions.bin");
    store.save_to_path(&store_path)?;
    let loaded =
        PartitionedClientSessionStore::load_from_path("part-1:https://localhost", &store_path)?;
    assert_eq!(loaded.kx_hint(&host_name), Some(rustls::NamedGroup::X25519));
    assert!(
        PartitionedClientSessionStore::load_from_path("part-2:https://other.test", &store_path)
            .is_err()
    );
    Ok(())
}

/// Builds a wire-encoded RFC 9849 `ECHConfigList` with one `V18` (`0xFE0D`) entry.
fn encode_ech_config_list(config_id: u8, public_name: &str, pk_r: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut contents = Vec::new();
    // HpkeKeyConfig: config_id(1) + kem_id(2 = X25519 0x0020) + public_key(u16 len) + cipher_suites(u16 len)
    contents.push(config_id);
    contents.extend_from_slice(&0x0020u16.to_be_bytes());
    contents.extend_from_slice(&u16::try_from(pk_r.len()).unwrap_or(0).to_be_bytes());
    contents.extend_from_slice(pk_r);
    contents.extend_from_slice(&4u16.to_be_bytes());
    contents.extend_from_slice(&0x0001u16.to_be_bytes()); // HKDF-SHA256
    contents.extend_from_slice(&0x0001u16.to_be_bytes()); // AES-128-GCM
    contents.push(64); // maximum_name_length
    let pn = public_name.as_bytes();
    contents.push(u8::try_from(pn.len()).unwrap_or(0));
    contents.extend_from_slice(pn);
    contents.extend_from_slice(&0u16.to_be_bytes()); // extensions len

    let mut ech_config = Vec::with_capacity(4 + contents.len());
    ech_config.extend_from_slice(&0xFE0Du16.to_be_bytes());
    ech_config.extend_from_slice(&u16::try_from(contents.len()).unwrap_or(0).to_be_bytes());
    ech_config.extend_from_slice(&contents);

    let mut list = Vec::with_capacity(2 + ech_config.len());
    list.extend_from_slice(&u16::try_from(ech_config.len()).unwrap_or(0).to_be_bytes());
    list.extend_from_slice(&ech_config);
    (ech_config, list)
}

#[test]
#[allow(clippy::too_many_lines)]
fn ech_is_accepted_end_to_end_and_rejects_wrong_key_or_corrupt_config() -> TestResult {
    let fx = CertFixtureDir::new("ech")?;
    let roots = fx.root_store()?;
    let (pk_r, sk_r) = DH_KEM_X25519_HKDF_SHA256_AES_128.generate_key_pair()?;
    let (ech_config_bytes, ech_config_list) = encode_ech_config_list(7, "public.example", &pk_r.0);

    // Feed through NET-10's HTTPS SVCB record extractor!
    let records = vec![SvcbRecord {
        priority: 1,
        target: ".".to_owned(),
        alpn: vec!["http/1.1".to_owned()],
        no_default_alpn: false,
        port: None,
        ipv4hint: Vec::new(),
        ipv6hint: Vec::new(),
        ech: Some(ech_config_list),
        has_unknown_mandatory: false,
    }];
    let selected_ech = ech_config_from_https_records(&records).ok_or("missing ech from SVCB")?;
    let ech_policy = EchPolicy::Enable {
        config_list: selected_ech.clone(),
        require_accepted: true,
    };

    // Corrupt ECHConfigList must fail fast.
    assert!(matches!(
        client_config_with_options(&TlsOptions {
            ech: EchPolicy::Enable {
                config_list: vec![0x00, 0x01, 0xFF],
                require_accepted: true,
            },
            ..TlsOptions::default()
        }),
        Err(AuxTlsError::EchConfig(_))
    ));

    // Issue ECDSA P-256 leaf for `secret.example` (simple signing in our minimal TLS 1.3 ECH server).
    let (secret_leaf, _, secret_key_der, secret_key_pem) = fx.issue_signed(
        "secret",
        &[
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-pkeyopt",
            "ec_param_enc:named_curve",
        ],
        "secret.example",
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:secret.example\n",
        None,
        None,
        "sha256",
    )?;
    let _ = secret_key_der;
    // Start minimal genuine TLS 1.3 ECH-accepting server.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let ca_der = fx.ca_cert_der.clone();
    let ech_cfg_srv = ech_config_bytes;
    let leaf_srv = secret_leaf;
    let srv_key_pem = secret_key_pem;
    let server = thread::spawn(move || -> TestResult<String> {
        let (mut sock, _) = listener.accept()?;
        let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(3)));
        let ch_outer_hs = read_tls_handshake_record(&mut sock)?;
        // Outer ClientHello must hide `secret.example` and expose `public.example`.
        assert!(
            !ch_outer_hs
                .windows(b"secret.example".len())
                .any(|w| w == b"secret.example")
        );
        let outer_sni = find_sni(&ch_outer_hs).ok_or("missing outer SNI")?;
        assert_eq!(outer_sni, "public.example");

        let (inner_ch_hs, inner_sni, client_x25519_pub) =
            decrypt_and_expand_inner_client_hello(&ch_outer_hs, &ech_cfg_srv, &sk_r)?;
        assert_eq!(inner_sni, "secret.example");

        // Run real TLS 1.3 X25519 + TLS_AES_128_GCM_SHA256 + ECDSA-P256-SHA256 flight with ECH accept_confirmation!
        serve_tls13_ech_accepted(
            &mut sock,
            &inner_ch_hs,
            &client_x25519_pub,
            &[leaf_srv, ca_der],
            &srv_key_pem,
        )?;
        Ok(inner_sni)
    });

    let cfg = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots.clone()),
        ech: ech_policy.clone(),
        ..TlsOptions::default()
    })?);
    let (resp, status) = attempt_tls_get(addr, "secret.example", cfg)?;
    assert_eq!(status, EchStatus::Accepted);
    assert!(resp.contains("AUX_TLS_OK!!"));
    assert_eq!(
        server.join().map_err(|_| "ech server panicked")??,
        "secret.example"
    );

    // Negative control: server that does NOT confirm ECH (`require_accepted: true` must reject!).
    let (pub_leaf, _, pub_key, _) = fx.issue_signed(
        "pub",
        &["rsa:2048"],
        "public.example",
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:public.example\n",
        None,
        None,
        "sha256",
    )?;
    let (addr_rej, srv_rej) = spawn_https_once(server_cfg_for(
        vec![pub_leaf, fx.ca_cert_der.clone()],
        pub_key,
    )?)?;
    let cfg_rej = Arc::new(client_config_with_options(&TlsOptions {
        alpn: vec![ALPN_HTTP11.to_vec()],
        roots: Some(roots),
        ech: EchPolicy::Enable {
            config_list: selected_ech,
            require_accepted: true,
        },
        ..TlsOptions::default()
    })?);
    let stream = std::net::TcpStream::connect_timeout(&addr_rej, Duration::from_secs(3))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut conn = ClientConnection::new(cfg_rej, server_name("secret.example")?)?;
    let mut tls = StreamOwned::new(conn, stream);
    while tls.conn.is_handshaking() {
        if tls.conn.complete_io(&mut tls.sock).is_err() {
            break;
        }
    }
    let ech_err = verify_ech_accepted(&tls.conn, &ech_policy);
    assert!(matches!(ech_err, Err(AuxTlsError::EchRejected { .. })));
    conn = tls.conn;
    assert_ne!(conn.ech_status(), EchStatus::Accepted);
    let _ = srv_rej.join();
    Ok(())
}

// --- Minimal RFC 9849 + TLS 1.3 helpers strictly for ECH loopback verification ---

fn read_tls_record(sock: &mut impl Read) -> TestResult<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    sock.read_exact(&mut hdr)?;
    let len = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
    let mut body = vec![0u8; len];
    sock.read_exact(&mut body)?;
    Ok((hdr[0], body))
}

fn write_tls_record(sock: &mut impl Write, content_type: u8, payload: &[u8]) -> TestResult<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = content_type;
    hdr[1] = 0x03;
    hdr[2] = 0x03;
    hdr[3..5].copy_from_slice(&u16::try_from(payload.len()).unwrap_or(0).to_be_bytes());
    sock.write_all(&hdr)?;
    sock.write_all(payload)?;
    Ok(())
}

fn read_tls_handshake_record(sock: &mut impl Read) -> TestResult<Vec<u8>> {
    let (ct, body) = read_tls_record(sock)?;
    if ct != 22 {
        return Err(format!("expected handshake record 22, got {ct}").into());
    }
    Ok(body)
}

type ChExt<'a> = (u16, usize, usize, &'a [u8]);
type ChParts<'a> = (&'a [u8], &'a [u8], &'a [u8], Vec<ChExt<'a>>);

fn parse_client_hello_parts(hs: &[u8]) -> TestResult<ChParts<'_>> {
    // handshake_type(1) + len(3) + version(2) + random(32)
    if hs.len() < 38 || hs[0] != 1 {
        return Err("not a ClientHello".into());
    }
    let random = &hs[6..38];
    let mut pos = 38;
    let sid_len = usize::from(hs[pos]);
    let session_id = &hs[pos + 1..pos + 1 + sid_len];
    pos += 1 + sid_len;
    let cs_len = usize::from(u16::from_be_bytes([hs[pos], hs[pos + 1]]));
    let cipher_suites = &hs[pos + 2..pos + 2 + cs_len];
    pos += 2 + cs_len;
    let comp_len = usize::from(hs[pos]);
    pos += 1 + comp_len;
    let exts_len = usize::from(u16::from_be_bytes([hs[pos], hs[pos + 1]]));
    pos += 2;
    let exts_end = pos + exts_len;
    let mut exts = Vec::new();
    while pos < exts_end {
        let etype = u16::from_be_bytes([hs[pos], hs[pos + 1]]);
        let elen = usize::from(u16::from_be_bytes([hs[pos + 2], hs[pos + 3]]));
        let dstart = pos + 4;
        let dend = dstart + elen;
        exts.push((etype, dstart, dend, &hs[dstart..dend]));
        pos = dend;
    }
    Ok((random, session_id, cipher_suites, exts))
}

fn find_sni(ch_hs: &[u8]) -> Option<String> {
    let (_, _, _, exts) = parse_client_hello_parts(ch_hs).ok()?;
    let (_, _, _, data) = exts.into_iter().find(|(t, _, _, _)| *t == 0)?;
    if data.len() < 5 {
        return None;
    }
    let nlen = usize::from(u16::from_be_bytes([data[3], data[4]]));
    core::str::from_utf8(data.get(5..5 + nlen)?)
        .ok()
        .map(str::to_owned)
}

#[allow(clippy::too_many_lines)]
fn decrypt_and_expand_inner_client_hello(
    outer_hs: &[u8],
    ech_config_bytes: &[u8],
    sk_r: &rustls::crypto::hpke::HpkePrivateKey,
) -> TestResult<(Vec<u8>, String, Vec<u8>)> {
    let (_, session_id, _, outer_exts) = parse_client_hello_parts(outer_hs)?;
    let (_, ech_start, _ech_end, ech_data) = outer_exts
        .iter()
        .copied()
        .find(|(t, _, _, _)| *t == 0xFE0D)
        .ok_or("missing ECH extension")?;
    // ECH type(1=0 outer) + kdf(2) + aead(2) + config_id(1) + enc(u16 len) + payload(u16 len)
    if ech_data[0] != 0 {
        return Err("expected outer ECH ext".into());
    }
    let enc_len = usize::from(u16::from_be_bytes([ech_data[6], ech_data[7]]));
    let enc_start = 8;
    let enc_end = enc_start + enc_len;
    let payload_len = usize::from(u16::from_be_bytes([
        ech_data[enc_end],
        ech_data[enc_end + 1],
    ]));
    let payload_start = enc_end + 2;
    let payload_end = payload_start + payload_len;
    let enc = EncapsulatedSecret(ech_data[enc_start..enc_end].to_vec());
    let payload = &ech_data[payload_start..payload_end];

    let mut outer_aad_hs = outer_hs.to_vec();
    for b in &mut outer_aad_hs[ech_start + payload_start..ech_start + payload_end] {
        *b = 0;
    }
    let mut info = Vec::with_capacity(8 + ech_config_bytes.len());
    info.extend_from_slice(b"tls ech\0");
    info.extend_from_slice(ech_config_bytes);
    let encoded_inner =
        DH_KEM_X25519_HKDF_SHA256_AES_128.open(&enc, &info, &outer_aad_hs[4..], payload, sk_r)?;

    // Expand EncodedClientHelloInner -> full ClientHelloInner handshake message.
    // version(2) + random(32) + legacy_session_id(0) + cipher_suites + comp(1,0) + exts
    let mut inner_body = Vec::with_capacity(encoded_inner.len() + 256);
    inner_body.extend_from_slice(&encoded_inner[..34]); // version + random
    let mut ipos = 34;
    let isid_len = usize::from(encoded_inner[ipos]);
    ipos += 1 + isid_len;
    inner_body.push(u8::try_from(session_id.len()).unwrap_or(0));
    inner_body.extend_from_slice(session_id);
    let cs_len = usize::from(u16::from_be_bytes([
        encoded_inner[ipos],
        encoded_inner[ipos + 1],
    ]));
    inner_body.extend_from_slice(&encoded_inner[ipos..ipos + 2 + cs_len]);
    ipos += 2 + cs_len;
    let comp_len = usize::from(encoded_inner[ipos]);
    inner_body.extend_from_slice(&encoded_inner[ipos..ipos + 1 + comp_len]);
    ipos += 1 + comp_len;
    let iexts_len = usize::from(u16::from_be_bytes([
        encoded_inner[ipos],
        encoded_inner[ipos + 1],
    ]));
    ipos += 2;
    let iexts_end = ipos + iexts_len;
    let mut expanded_exts = Vec::new();
    while ipos < iexts_end {
        let etype = u16::from_be_bytes([encoded_inner[ipos], encoded_inner[ipos + 1]]);
        let elen = usize::from(u16::from_be_bytes([
            encoded_inner[ipos + 2],
            encoded_inner[ipos + 3],
        ]));
        let edata = &encoded_inner[ipos + 4..ipos + 4 + elen];
        ipos += 4 + elen;
        if etype == 0xFD00 {
            // outer_extensions compression: list of 16-bit ext types to copy from outer ClientHello.
            let list_len = usize::from(edata[0]);
            for chunk in edata[1..=list_len].as_chunks::<2>().0 {
                let target_t = u16::from_be_bytes([chunk[0], chunk[1]]);
                let (_, _, _, odata) = outer_exts
                    .iter()
                    .copied()
                    .find(|(t, _, _, _)| *t == target_t)
                    .ok_or("missing referenced outer ext")?;
                expanded_exts.extend_from_slice(&target_t.to_be_bytes());
                expanded_exts
                    .extend_from_slice(&u16::try_from(odata.len()).unwrap_or(0).to_be_bytes());
                expanded_exts.extend_from_slice(odata);
            }
        } else {
            expanded_exts.extend_from_slice(&etype.to_be_bytes());
            expanded_exts.extend_from_slice(&u16::try_from(edata.len()).unwrap_or(0).to_be_bytes());
            expanded_exts.extend_from_slice(edata);
        }
    }
    inner_body.extend_from_slice(
        &u16::try_from(expanded_exts.len())
            .unwrap_or(0)
            .to_be_bytes(),
    );
    inner_body.extend_from_slice(&expanded_exts);
    let mut inner_hs = Vec::with_capacity(4 + inner_body.len());
    inner_hs.push(1);
    let l = inner_body.len();
    inner_hs.push(u8::try_from((l >> 16) & 0xFF).unwrap_or(0));
    inner_hs.push(u8::try_from((l >> 8) & 0xFF).unwrap_or(0));
    inner_hs.push(u8::try_from(l & 0xFF).unwrap_or(0));
    inner_hs.extend_from_slice(&inner_body);

    let sni = find_sni(&inner_hs).ok_or("missing inner SNI")?;
    let (_, _, _, iexts) = parse_client_hello_parts(&inner_hs)?;
    let (_, _, _, ks_data) = iexts
        .into_iter()
        .find(|(t, _, _, _)| *t == 0x0033)
        .ok_or("missing key_share")?;
    let mut kpos = 2;
    let mut client_x25519 = None;
    while kpos + 4 <= ks_data.len() {
        let grp = u16::from_be_bytes([ks_data[kpos], ks_data[kpos + 1]]);
        let klen = usize::from(u16::from_be_bytes([ks_data[kpos + 2], ks_data[kpos + 3]]));
        if grp == 0x001D {
            client_x25519 = Some(ks_data[kpos + 4..kpos + 4 + klen].to_vec());
            break;
        }
        kpos += 4 + klen;
    }
    Ok((inner_hs, sni, client_x25519.ok_or("no X25519 key_share")?))
}

struct HkdfLen(usize);
impl aws_lc_rs::hkdf::KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> Prk {
    Salt::new(HKDF_SHA256, salt).extract(ikm)
}

fn hkdf_expand_label(
    prk: &Prk,
    label: &[u8],
    context: &[u8],
    out_len: usize,
) -> TestResult<Vec<u8>> {
    let mut info = Vec::with_capacity(2 + 1 + 6 + label.len() + 1 + context.len());
    info.extend_from_slice(&u16::try_from(out_len).unwrap_or(0).to_be_bytes());
    info.push(u8::try_from(6 + label.len()).unwrap_or(0));
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(u8::try_from(context.len()).unwrap_or(0));
    info.extend_from_slice(context);
    let info_slices = [info.as_slice()];
    let okm = prk.expand(&info_slices, HkdfLen(out_len))?;
    let mut out = vec![0u8; out_len];
    okm.fill(&mut out)?;
    Ok(out)
}

fn derive_secret(prk: &Prk, label: &[u8], transcript: &[u8]) -> TestResult<Vec<u8>> {
    hkdf_expand_label(prk, label, digest(&SHA256, transcript).as_ref(), 32)
}

fn aes128_gcm_seal(
    key: &[u8],
    iv: &[u8],
    seq: u64,
    aad: &[u8],
    plain: &[u8],
) -> TestResult<Vec<u8>> {
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(iv);
    for (i, b) in seq.to_be_bytes().iter().enumerate() {
        nonce_bytes[4 + i] ^= b;
    }
    let lsk = LessSafeKey::new(UnboundKey::new(&aws_lc_rs::aead::AES_128_GCM, key)?);
    let mut buf = plain.to_vec();
    lsk.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(aad),
        &mut buf,
    )?;
    Ok(buf)
}

fn aes128_gcm_open(key: &[u8], iv: &[u8], seq: u64, aad: &[u8], ct: &[u8]) -> TestResult<Vec<u8>> {
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(iv);
    for (i, b) in seq.to_be_bytes().iter().enumerate() {
        nonce_bytes[4 + i] ^= b;
    }
    let lsk = LessSafeKey::new(UnboundKey::new(&aws_lc_rs::aead::AES_128_GCM, key)?);
    let mut buf = ct.to_vec();
    let plain = lsk.open_in_place(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(aad),
        &mut buf,
    )?;
    Ok(plain.to_vec())
}

fn wrap_hs(msg_type: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(msg_type);
    let l = body.len();
    out.push(u8::try_from((l >> 16) & 0xFF).unwrap_or(0));
    out.push(u8::try_from((l >> 8) & 0xFF).unwrap_or(0));
    out.push(u8::try_from(l & 0xFF).unwrap_or(0));
    out.extend_from_slice(body);
    out
}

fn send_enc_record(
    sock: &mut impl Write,
    key: &[u8],
    iv: &[u8],
    seq: &mut u64,
    inner_type: u8,
    plain: &[u8],
) -> TestResult<()> {
    let mut padded = plain.to_vec();
    padded.push(inner_type);
    let aad_len = u16::try_from(padded.len() + 16).unwrap_or(0);
    let mut aad = [23u8, 0x03, 0x03, 0, 0];
    aad[3..5].copy_from_slice(&aad_len.to_be_bytes());
    let ct = aes128_gcm_seal(key, iv, *seq, &aad, &padded)?;
    *seq += 1;
    write_tls_record(sock, 23, &ct)
}

fn recv_enc_record(
    sock: &mut impl Read,
    key: &[u8],
    iv: &[u8],
    seq: &mut u64,
) -> TestResult<(u8, Vec<u8>)> {
    loop {
        let (ct_type, body) = read_tls_record(sock)?;
        if ct_type == 20 {
            continue; // skip middlebox ChangeCipherSpec
        }
        if ct_type != 23 {
            return Err(format!("expected app data record 23, got {ct_type}").into());
        }
        let mut aad = [23u8, 0x03, 0x03, 0, 0];
        aad[3..5].copy_from_slice(&u16::try_from(body.len()).unwrap_or(0).to_be_bytes());
        let plain = aes128_gcm_open(key, iv, *seq, &aad, &body)?;
        *seq += 1;
        let trimmed_len = plain
            .iter()
            .rposition(|&b| b != 0)
            .ok_or("empty inner plaintext")?;
        return Ok((plain[trimmed_len], plain[..trimmed_len].to_vec()));
    }
}

#[allow(clippy::too_many_lines)]
fn serve_tls13_ech_accepted(
    sock: &mut (impl Read + Write),
    inner_ch_hs: &[u8],
    client_x25519_pub: &[u8],
    chain: &[CertificateDer<'static>],
    leaf_key_pem: &[u8],
) -> TestResult<()> {
    let rng = SystemRandom::new();
    let (inner_random, session_id, _, _) = parse_client_hello_parts(inner_ch_hs)?;
    let srv_eph = EphemeralPrivateKey::generate(&X25519, &rng)?;
    let srv_pub = srv_eph.compute_public_key()?;

    // Build ServerHello with zeroed random[24..32] first to compute ECH accept_confirmation.
    let mut sh_random = [0u8; 32];
    aws_lc_rs::rand::SecureRandom::fill(&rng, &mut sh_random[..24])?;
    let mut sh_body = Vec::new();
    sh_body.extend_from_slice(&[0x03, 0x03]);
    sh_body.extend_from_slice(&sh_random);
    sh_body.push(u8::try_from(session_id.len()).unwrap_or(0));
    sh_body.extend_from_slice(session_id);
    sh_body.extend_from_slice(&0x1301u16.to_be_bytes()); // TLS_AES_128_GCM_SHA256
    sh_body.push(0);
    let mut sh_exts = Vec::new();
    sh_exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x02, 0x03, 0x04]); // supported_versions = 1.3
    sh_exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1D, 0x00, 0x20]); // key_share X25519
    sh_exts.extend_from_slice(srv_pub.as_ref());
    sh_body.extend_from_slice(&u16::try_from(sh_exts.len()).unwrap_or(0).to_be_bytes());
    sh_body.extend_from_slice(&sh_exts);

    let mut sh_zero_hs = wrap_hs(2, &sh_body);
    let mut conf_transcript = Vec::with_capacity(inner_ch_hs.len() + sh_zero_hs.len());
    conf_transcript.extend_from_slice(inner_ch_hs);
    conf_transcript.extend_from_slice(&sh_zero_hs);
    let ech_prk = hkdf_extract(&[0u8; 32], inner_random);
    let accept_conf = hkdf_expand_label(
        &ech_prk,
        b"ech accept confirmation",
        digest(&SHA256, &conf_transcript).as_ref(),
        8,
    )?;
    sh_zero_hs[6 + 24..6 + 32].copy_from_slice(&accept_conf);
    write_tls_record(sock, 22, &sh_zero_hs)?;
    write_tls_record(sock, 20, &[1])?; // middlebox compat ChangeCipherSpec

    let mut transcript = Vec::new();
    transcript.extend_from_slice(inner_ch_hs);
    transcript.extend_from_slice(&sh_zero_hs);

    let peer_pub = DhPublicKey::new(&X25519, client_x25519_pub);
    let shared_secret = aws_lc_rs::agreement::agree_ephemeral(
        srv_eph,
        peer_pub,
        aws_lc_rs::error::Unspecified,
        |ss| Ok(ss.to_vec()),
    )?;
    let early_secret = hkdf_extract(&[0u8; 32], &[0u8; 32]);
    let derived_hs = derive_secret(&early_secret, b"derived", &[])?;
    let hs_secret = hkdf_extract(&derived_hs, &shared_secret);
    let c_hs_traffic = derive_secret(&hs_secret, b"c hs traffic", &transcript)?;
    let s_hs_traffic = derive_secret(&hs_secret, b"s hs traffic", &transcript)?;
    let s_hs_prk = Prk::new_less_safe(HKDF_SHA256, &s_hs_traffic);
    let c_hs_prk = Prk::new_less_safe(HKDF_SHA256, &c_hs_traffic);
    let s_hs_key = hkdf_expand_label(&s_hs_prk, b"key", &[], 16)?;
    let s_hs_iv = hkdf_expand_label(&s_hs_prk, b"iv", &[], 12)?;
    let c_hs_key = hkdf_expand_label(&c_hs_prk, b"key", &[], 16)?;
    let c_hs_iv = hkdf_expand_label(&c_hs_prk, b"iv", &[], 12)?;

    let mut s_seq = 0u64;
    let ee_hs = wrap_hs(8, &[0, 0]);
    transcript.extend_from_slice(&ee_hs);
    send_enc_record(sock, &s_hs_key, &s_hs_iv, &mut s_seq, 22, &ee_hs)?;

    let mut cert_body = Vec::new();
    cert_body.push(0); // cert req context len
    let mut entries = Vec::new();
    for c in chain {
        let len = c.as_ref().len();
        entries.push(u8::try_from((len >> 16) & 0xFF).unwrap_or(0));
        entries.push(u8::try_from((len >> 8) & 0xFF).unwrap_or(0));
        entries.push(u8::try_from(len & 0xFF).unwrap_or(0));
        entries.extend_from_slice(c.as_ref());
        entries.extend_from_slice(&[0, 0]); // extensions
    }
    let el = entries.len();
    cert_body.push(u8::try_from((el >> 16) & 0xFF).unwrap_or(0));
    cert_body.push(u8::try_from((el >> 8) & 0xFF).unwrap_or(0));
    cert_body.push(u8::try_from(el & 0xFF).unwrap_or(0));
    cert_body.extend_from_slice(&entries);
    let cert_hs = wrap_hs(11, &cert_body);
    transcript.extend_from_slice(&cert_hs);
    send_enc_record(sock, &s_hs_key, &s_hs_iv, &mut s_seq, 22, &cert_hs)?;

    // CertificateVerify (ECDSA P-256 SHA-256 = 0x0403).
    let leaf_key = PrivateKeyDer::from_pem_slice(leaf_key_pem)?;
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, leaf_key.secret_der())?;
    let mut cv_input = vec![0x20u8; 64];
    cv_input.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
    cv_input.extend_from_slice(digest(&SHA256, &transcript).as_ref());
    let sig = kp.sign(&rng, &cv_input)?;
    let mut cv_body = Vec::with_capacity(4 + sig.as_ref().len());
    cv_body.extend_from_slice(&0x0403u16.to_be_bytes());
    cv_body.extend_from_slice(&u16::try_from(sig.as_ref().len()).unwrap_or(0).to_be_bytes());
    cv_body.extend_from_slice(sig.as_ref());
    let cv_hs = wrap_hs(15, &cv_body);
    transcript.extend_from_slice(&cv_hs);
    send_enc_record(sock, &s_hs_key, &s_hs_iv, &mut s_seq, 22, &cv_hs)?;

    // Server Finished.
    let s_fin_key = hkdf_expand_label(&s_hs_prk, b"finished", &[], 32)?;
    let s_fin_hmac = aws_lc_rs::hmac::sign(
        &aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, &s_fin_key),
        digest(&SHA256, &transcript).as_ref(),
    );
    let s_fin_hs = wrap_hs(20, s_fin_hmac.as_ref());
    transcript.extend_from_slice(&s_fin_hs);
    send_enc_record(sock, &s_hs_key, &s_hs_iv, &mut s_seq, 22, &s_fin_hs)?;
    sock.flush()?;

    // Application traffic secrets (derived before client Finished).
    let master_salt = derive_secret(&hs_secret, b"derived", &[])?;
    let master = hkdf_extract(&master_salt, &[0u8; 32]);
    let c_app = derive_secret(&master, b"c ap traffic", &transcript)?;
    let s_app = derive_secret(&master, b"s ap traffic", &transcript)?;
    let c_app_prk = Prk::new_less_safe(HKDF_SHA256, &c_app);
    let s_app_prk = Prk::new_less_safe(HKDF_SHA256, &s_app);
    let c_app_key = hkdf_expand_label(&c_app_prk, b"key", &[], 16)?;
    let c_app_iv = hkdf_expand_label(&c_app_prk, b"iv", &[], 12)?;
    let s_app_key = hkdf_expand_label(&s_app_prk, b"key", &[], 16)?;
    let s_app_iv = hkdf_expand_label(&s_app_prk, b"iv", &[], 12)?;

    let mut c_hs_seq = 0u64;
    let (rec_t, c_fin) = recv_enc_record(sock, &c_hs_key, &c_hs_iv, &mut c_hs_seq)?;
    if rec_t != 22 || c_fin.first() != Some(&20) {
        return Err("expected client Finished".into());
    }
    let mut c_app_seq = 0u64;
    let mut s_app_seq = 0u64;
    let (app_t, req) = recv_enc_record(sock, &c_app_key, &c_app_iv, &mut c_app_seq)?;
    if app_t != 23 || !req.starts_with(b"GET /") {
        return Err("expected HTTP GET over ECH TLS 1.3".into());
    }
    send_enc_record(
        sock,
        &s_app_key,
        &s_app_iv,
        &mut s_app_seq,
        23,
        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nAUX_TLS_OK!!\n",
    )?;
    // Send TLS 1.3 close_notify alert (warning=1, close_notify=0).
    send_enc_record(sock, &s_app_key, &s_app_iv, &mut s_app_seq, 21, &[1, 0])?;
    sock.flush()?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn chrome_160_rejects_every_invalid_badssl_fixture_matching_aux() -> TestResult {
    let chrome = Path::new(
        "/Volumes/1TB/aux-engine/.corpora/oracles/chrome-for-testing/160.0.8195.7/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    if !chrome.exists() {
        return Ok(());
    }
    let fx = CertFixtureDir::new("chrome")?;
    let san_local = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n";
    let (exp_leaf, _, exp_key, _) = fx.issue_signed(
        "c_exp",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        Some(("20200101000000Z", "20210101000000Z")),
        "sha256",
    )?;
    let (nyv_leaf, _, nyv_key, _) = fx.issue_signed(
        "c_nyv",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        Some(("20350101000000Z", "20360101000000Z")),
        "sha256",
    )?;
    let (wh_leaf, _, wh_key, _) = fx.issue_signed(
        "c_wh",
        &["rsa:2048"],
        "other.example",
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:other.example\n",
        None,
        None,
        "sha256",
    )?;
    let (ss_leaf, ss_key) =
        fx.make_self_signed("c_ss", "localhost", "DNS:localhost,IP:127.0.0.1")?;
    let (sha1_leaf, _, sha1_key, _) = fx.issue_signed(
        "c_sha1",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha1",
    )?;

    let cases = [
        ("expired", vec![exp_leaf, fx.ca_cert_der.clone()], exp_key),
        (
            "not-yet-valid",
            vec![nyv_leaf, fx.ca_cert_der.clone()],
            nyv_key,
        ),
        ("wrong-host", vec![wh_leaf, fx.ca_cert_der.clone()], wh_key),
        ("self-signed", vec![ss_leaf], ss_key),
        ("sha1", vec![sha1_leaf, fx.ca_cert_der.clone()], sha1_key),
    ];
    for (label, chain, key) in cases {
        let (addr, srv) = spawn_https_once(server_cfg_for(chain, key)?)?;
        let profile = fx.path.join(format!("profile-{label}"));
        let out = Command::new(chrome)
            .args([
                "--headless=new",
                "--no-first-run",
                "--disable-gpu",
                &format!("--user-data-dir={}", path_str(&profile)?),
                "--dump-dom",
                &format!("https://localhost:{}/", addr.port()),
            ])
            .output()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("AUX_TLS_OK!!"),
            "Chrome 160 unexpectedly accepted {label}: {stdout}"
        );
        let _ = srv.join();
    }

    // Serve weak RSA-1024 via `openssl s_server` so Chrome 160 tests a real RSA-1024 server key.
    let (_w1024_leaf, _, _, _) = fx.issue_signed(
        "c_1024",
        &["rsa:1024"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let probe = TcpListener::bind("127.0.0.1:0")?;
    let w1024_port = probe.local_addr()?.port();
    drop(probe);
    let mut openssl_srv = Command::new("openssl")
        .args([
            "s_server",
            "-accept",
            &format!("127.0.0.1:{w1024_port}"),
            "-cert",
            path_str(&fx.path.join("c_1024.crt"))?,
            "-key",
            path_str(&fx.path.join("c_1024.key"))?,
            "-CAfile",
            path_str(&fx.ca_dir.join("ca.crt"))?,
            "-cipher",
            "DEFAULT:@SECLEVEL=0",
            "-www",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    thread::sleep(Duration::from_millis(250));
    let profile = fx.path.join("profile-rsa-1024");
    let out = Command::new(chrome)
        .args([
            "--headless=new",
            "--no-first-run",
            "--disable-gpu",
            &format!("--user-data-dir={}", path_str(&profile)?),
            "--dump-dom",
            &format!("https://localhost:{w1024_port}/"),
        ])
        .output()?;
    let _ = openssl_srv.kill();
    let _ = openssl_srv.wait();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("Secure Renegotiation") && !stdout.contains("CIPHER"),
        "Chrome 160 unexpectedly accepted rsa-1024: {stdout}"
    );
    Ok(())
}

fn build_duplicate_sct_cert_der() -> Vec<u8> {
    let sct_ext_tlv = der_tlv(
        0x30,
        &[
            der_tlv(
                0x06,
                &[0x2B, 0x06, 0x01, 0x04, 0x01, 0xD6, 0x79, 0x02, 0x04, 0x02],
            ),
            der_tlv(0x04, &der_tlv(0x04, &[0x00, 0x00])),
        ]
        .concat(),
    );
    let dup_exts = der_tlv(
        0xA3,
        &der_tlv(0x30, &[sct_ext_tlv.clone(), sct_ext_tlv].concat()),
    );
    let sha256_alg = der_tlv(
        0x30,
        &der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]),
    );
    let empty_name = der_tlv(0x30, &[]);
    let validity = der_tlv(
        0x30,
        &[
            der_tlv(0x17, b"260101000000Z"),
            der_tlv(0x17, b"270101000000Z"),
        ]
        .concat(),
    );
    let tbs = der_tlv(
        0x30,
        &[
            der_tlv(0xA0, &der_tlv(0x02, &[2])),
            der_tlv(0x02, &[1]),
            sha256_alg.clone(),
            empty_name.clone(),
            validity,
            empty_name,
            der_tlv(0x30, &[]),
            dup_exts,
        ]
        .concat(),
    );
    der_tlv(0x30, &[tbs, sha256_alg, der_tlv(0x03, &[0])].concat())
}

#[test]
fn verifier_hardening_rejects_spoofed_errors_weak_intermediates_and_duplicate_scts()
-> TestResult<()> {
    #[derive(Debug)]
    struct SpoofMsg;
    impl std::fmt::Display for SpoofMsg {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("self-signed weak SHA-1 SCT spoof")
        }
    }
    impl std::error::Error for SpoofMsg {}

    // 1. Substring spoofing in CertificateError::Other never maps to SelfSigned/MissingSct/WeakKeyOrSignature.
    let spoofed = rustls::Error::InvalidCertificate(rustls::CertificateError::Other(
        rustls::OtherError(Arc::new(SpoofMsg)),
    ));
    assert_eq!(classify_tls_error(&spoofed), CertErrorCode::Other);

    // 2. Weak intermediate (SHA-1) is rejected even when the leaf uses RSA-2048 + SHA-256.
    let fx = CertFixtureDir::new("hardening")?;
    let roots = fx.root_store()?;
    let san_local = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n";
    let (good_leaf, _, _, _) = fx.issue_signed(
        "good-leaf",
        &["rsa:2048"],
        "localhost",
        san_local,
        None,
        None,
        "sha256",
    )?;
    let (weak_inter, _, _, _) = fx.issue_signed(
        "weak-inter",
        &["rsa:2048"],
        "Weak Intermediate",
        "basicConstraints=CA:TRUE\n",
        None,
        None,
        "sha1",
    )?;
    let verifier = ae_net::tls::AuxServerCertVerifier::new(ae_net::tls::webpki_verifier(roots)?);
    let rerr = rustls::client::danger::ServerCertVerifier::verify_server_cert(
        &verifier,
        &good_leaf,
        std::slice::from_ref(&weak_inter),
        &server_name("localhost")?,
        &[],
        rustls::pki_types::UnixTime::now(),
    )
    .err()
    .ok_or("weak intermediate must be rejected")?;
    assert_eq!(classify_tls_error(&rerr), CertErrorCode::WeakKeyOrSignature);

    // 3. Duplicate OID_CT_SCT_LIST extensions are rejected as MalformedCertificate.
    let dup_leaf_der = build_duplicate_sct_cert_der();
    let dup_res = verify_certificate_transparency(
        &dup_leaf_der,
        Some(fx.ca_cert_der.as_ref()),
        None,
        &CtLogList::new(Vec::new()),
        1,
        now_unix(),
    );
    assert_eq!(dup_res, Err(CtError::MalformedCertificate));

    // 4. Atomic private saves leave no leftover `.tmp-*` files across repeated writes.
    let exc_store = CertificateExceptionStore::new();
    let exc_path = fx.path.join("exceptions.bin");
    exc_store.save_to_path(&exc_path, now_unix())?;
    exc_store.save_to_path(&exc_path, now_unix())?;
    let sess_store = PartitionedClientSessionStore::new("part-a");
    let sess_path = fx.path.join("sessions.bin");
    sess_store.save_to_path(&sess_path)?;
    sess_store.save_to_path(&sess_path)?;
    for entry in std::fs::read_dir(&fx.path)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".tmp-"),
            "unexpected leftover temp file: {name}"
        );
    }
    Ok(())
}
