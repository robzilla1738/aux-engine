#![forbid(unsafe_code)]
//! Minimal <= 200-line embedding example (`HOST-11b` gate).
//!
//! Opens a live `https://` URL (defaulting to a local loopback TLS server when
//! none is passed) with OS-sandboxed `ae-renderer` child isolation and prints
//! the CPU frame dimensions delivered through `ae_embed::async_sdk::FrameSink`.
//! The only engine crate named anywhere is `ae-embed` (SPEC §21 boundary).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ae_embed::BrowserRuntimeConfig;
use ae_embed::async_sdk::{
    DefaultAsyncDelegate, DeliveredFrame, FramePayload, FrameSink, NavigationRequest, ScriptWorld,
};
use ae_embed::sdk::{HostSurface, PartitionSpec};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

#[derive(Debug, Default)]
struct CountingSink(Mutex<Vec<DeliveredFrame>>);

impl FrameSink for CountingSink {
    fn on_frame(&self, frame: DeliveredFrame) {
        if let Ok(mut frames) = self.0.lock() {
            frames.push(frame);
        }
    }
}

fn find_renderer() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("ae-renderer");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("ae-renderer binary not found next to example executable".into())
}

fn self_signed_config(cn: &str, extensions: &str) -> String {
    format!(
        "[req]\ndistinguished_name = dn\nx509_extensions = ext\nprompt = no\n\
         [dn]\nCN = {cn}\n[ext]\n{extensions}"
    )
}

fn start_loopback_https() -> Result<(String, Arc<rustls::ClientConfig>), Box<dyn std::error::Error>>
{
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!("ae-browser-ex-{stamp}"));
    std::fs::create_dir_all(&dir)?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let config_path = dir.join("openssl.cnf");
    std::fs::write(
        &config_path,
        self_signed_config(
            "localhost",
            "subjectAltName=DNS:localhost,IP:127.0.0.1\n\
             basicConstraints=critical,CA:FALSE\n\
             keyUsage=critical,digitalSignature,keyEncipherment\n\
             extendedKeyUsage=serverAuth\n",
        ),
    )?;
    let status = Command::new("openssl")
        .args([
            "req",
            "-config",
            &config_path.to_string_lossy(),
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &key_path.to_string_lossy(),
            "-out",
            &cert_path.to_string_lossy(),
            "-days",
            "1",
        ])
        .status()?;
    if !status.success() {
        return Err("openssl cert generation failed".into());
    }
    let cert = CertificateDer::from_pem_file(&cert_path)?;
    let key = PrivateKeyDer::from_pem_file(&key_path)?;
    let _ = std::fs::remove_dir_all(&dir);

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone())?;
    let client_cfg = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let server_cfg = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?,
    );
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(conn) = rustls::ServerConnection::new(Arc::clone(&server_cfg)) else {
                continue;
            };
            let mut tls = rustls::StreamOwned::new(conn, stream);
            let mut req_buf = [0_u8; 4096];
            let _ = tls.read(&mut req_buf);
            let html = "<!doctype html><html><head><title>Aux Live HTTPS</title></head>\
                        <body style='background:#0f172a;color:#f8fafc'><h1>Hello from ae-browser</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            let _ = tls.write_all(resp.as_bytes());
        }
    });
    Ok((format!("https://127.0.0.1:{}/", addr.port()), client_cfg))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli_url = std::env::args().nth(1);
    let mut cfg = BrowserRuntimeConfig::new(find_renderer()?);
    let url = if let Some(url) = cli_url {
        url
    } else {
        let (url, tls) = start_loopback_https()?;
        cfg.tls_config = Some(tls);
        url
    };

    let engine = ae_embed::launch_browser(cfg)?;
    let partition = engine.partition(PartitionSpec::ephemeral("minimal-browser"))?;
    let sink = Arc::new(CountingSink::default());
    let view = partition.create_view(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        Arc::new(DefaultAsyncDelegate),
        sink.clone(),
    )?;
    let _nav = view.navigate(NavigationRequest::get(&url)).wait()?;
    let title = view.evaluate(ScriptWorld::Main, "document.title").wait()?;
    let frames = sink.0.lock().map_err(|_| "sink poisoned")?;
    let frame = frames.last().ok_or("no CPU frame delivered")?;
    let non_bg = match &frame.payload {
        FramePayload::CpuRgba8 { bytes, .. } => bytes.len(),
        FramePayload::GpuHandle { .. } => 0,
    };
    let _ = writeln!(
        std::io::stdout(),
        "url={url} title={} os_pid={:?} frame={}x{} bytes={non_bg}",
        title.as_display_string(),
        view.renderer_os_pid(),
        frame.width,
        frame.height
    );
    drop(frames);
    view.close()?;
    engine.shutdown()?;
    Ok(())
}
