#![forbid(unsafe_code)]
//! End-to-end HOST-11b gate test: live loopback TLS `https://`, site-isolated
//! sandboxed `ae-renderer` children with distinct OS PIDs, `FrameSink` CPU RGBA8
//! frame delivery, cross-thread `Send + Sync` usage, crash containment, and full
//! SPEC §21 async SDK lifecycle.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ae_browser::contract::{
    AgentAction, AsyncEngine, AudioTap, DataKinds, DefaultAsyncDelegate, DeliveredFrame,
    ExtensionManifest, FramePayload, FrameSink, HostSurface, NavigationRequest, PageSnapshotBlob,
    PartitionSpec, ReadOptions, ScriptWorld, SnapshotOptions, Timestamp, TreeOptions,
};
use ae_browser::{BrowserRuntime, BrowserRuntimeConfig};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};

#[derive(Debug, Default)]
struct RecordingSink {
    frames: Mutex<Vec<DeliveredFrame>>,
}

impl FrameSink for RecordingSink {
    fn on_frame(&self, frame: DeliveredFrame) {
        if let Ok(mut guard) = self.frames.lock() {
            guard.push(frame);
        }
    }
}

#[derive(Debug, Default)]
struct RecordingAudioTap;

impl AudioTap for RecordingAudioTap {
    fn on_pcm_f32(&self, _sample_rate_hz: u32, _channels: u16, _samples: &[f32]) {}
}

fn find_renderer() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("ae-renderer");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("ae-renderer binary not found next to test executable".into())
}

fn self_signed_config(cn: &str, extensions: &str) -> String {
    format!(
        "[req]\ndistinguished_name = dn\nx509_extensions = ext\nprompt = no\n\
         [dn]\nCN = {cn}\n[ext]\n{extensions}"
    )
}

fn start_https_and_http_servers()
-> Result<(u16, u16, Arc<rustls::ClientConfig>), Box<dyn std::error::Error>> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!("ae-browser-test-{stamp}"));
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
    assert!(status.success(), "openssl cert generation failed");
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
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(conn) = rustls::ServerConnection::new(Arc::clone(&server_cfg)) else {
                continue;
            };
            let mut tls = rustls::StreamOwned::new(conn, stream);
            let mut req_buf = [0_u8; 4096];
            let _ = tls.read(&mut req_buf);
            let body = "<!doctype html><html><head><title>Site A</title></head>\
                 <body style='background:#1e3a8a;color:#fff'><main><h1>Site Alpha</h1>\
                 <button>Alpha Action</button></main></body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tls.write_all(response.as_bytes());
        }
    });
    let http_listener = TcpListener::bind("127.0.0.1:0")?;
    let http_port = http_listener.local_addr()?.port();
    std::thread::spawn(move || {
        for mut stream in http_listener.incoming().flatten() {
            let mut req_buf = [0_u8; 4096];
            let _ = stream.read(&mut req_buf);
            let body = "<!doctype html><html><head><title>Site B</title></head>\
                 <body style='background:#14532d;color:#fff'><main><h1>Site Beta</h1>\
                 <button>Beta Action</button></main></body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    Ok((port, http_port, client_cfg))
}

fn non_uniform_pixels(frame: &DeliveredFrame) -> bool {
    match &frame.payload {
        FramePayload::CpuRgba8 { bytes, .. } => {
            let (pixels, _) = bytes.as_chunks::<4>();
            pixels.len() >= 2 && pixels.iter().any(|p| p != &pixels[0])
        }
        FramePayload::GpuHandle { .. } => true,
    }
}

fn exercise_spec21_apis(
    engine: &AsyncEngine,
    partition: &ae_browser::contract::AsyncStoragePartition,
    view_a: &ae_browser::contract::AsyncWebView,
) -> Result<(), Box<dyn std::error::Error>> {
    // Extensions are not run yet, so none installs.
    let installed = engine.extensions().install(ExtensionManifest {
        name: "TestExt".to_owned(),
        version: "0.1.0".to_owned(),
        permissions: Vec::new(),
    });
    assert!(installed.is_err());
    assert_eq!(engine.extensions().list().len(), 0);

    let tree = view_a.semantic_tree(TreeOptions::default()).wait()?;
    assert_ne!(tree.nodes.len(), 0);
    let page = view_a.read_page(ReadOptions::default()).wait()?;
    assert_eq!(page.title, "Site A");
    assert!(page.text.contains("Site Alpha"));
    let action = view_a.perform(AgentAction::WaitIdle).wait()?;
    assert!(action.ok);
    let snap = view_a.atomic_snapshot(SnapshotOptions::default()).wait()?;
    assert!(snap.frame.is_some());

    let serialize = view_a.serialize_state().wait();
    let message = serialize
        .err()
        .ok_or("serialize_state succeeded")?
        .to_string();
    assert!(message.contains("AGENT-02"), "{message}");
    let fork = view_a.fork_ephemeral().wait();
    let message = fork.err().ok_or("fork_ephemeral succeeded")?.to_string();
    assert!(message.contains("AGENT-02"), "{message}");
    let blob = PageSnapshotBlob::encode("https://example.invalid/", "<p>x</p>")?;
    let restore = view_a.restore_state(blob).wait();
    let message = restore.err().ok_or("restore_state succeeded")?.to_string();
    assert!(message.contains("AGENT-02"), "{message}");

    // No audio is played and no DevTools server runs yet.
    assert!(
        view_a
            .attach_audio_tap(Arc::new(RecordingAudioTap))
            .is_err()
    );
    assert_eq!(view_a.active_audio_taps(), 0);
    assert!(view_a.devtools_endpoint().is_err());
    partition.clear_data(
        DataKinds::COOKIES.union(DataKinds::CACHE),
        Timestamp::epoch(),
    )?;
    Ok(())
}

#[test]
fn live_https_isolated_sites_deliver_cpu_frames_and_survive_sibling_kill()
-> Result<(), Box<dyn std::error::Error>> {
    let (tls_port, plain_port, tls_config) = start_https_and_http_servers()?;
    let mut cfg = BrowserRuntimeConfig::new(find_renderer()?);
    cfg.tls_config = Some(tls_config);

    let engine = AsyncEngine::new(BrowserRuntime::start(cfg)?);
    let partition = engine.partition(PartitionSpec::ephemeral("live-https"))?;
    let sink_a = Arc::new(RecordingSink::default());
    let sink_b = Arc::new(RecordingSink::default());
    let view_a = partition.create_view(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        Arc::new(DefaultAsyncDelegate),
        sink_a.clone(),
    )?;
    let view_b = partition.create_view(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        Arc::new(DefaultAsyncDelegate),
        sink_b.clone(),
    )?;

    let url_a = format!("https://127.0.0.1:{tls_port}/site-a");
    let url_b = format!("http://127.0.0.1:{plain_port}/site-b");
    let _ = view_a.navigate(NavigationRequest::get(&url_a)).wait()?;
    let _ = view_b.navigate(NavigationRequest::get(&url_b)).wait()?;

    let pid_a = view_a.renderer_os_pid().ok_or("site A missing OS PID")?;
    let pid_b = view_b.renderer_os_pid().ok_or("site B missing OS PID")?;
    assert_ne!(
        pid_a, pid_b,
        "distinct sites must run in distinct OS renderer processes"
    );

    // Cross-thread Send + Sync evaluation check.
    let eval_view = view_a.clone();
    let title_a = std::thread::spawn(move || {
        eval_view
            .evaluate(ScriptWorld::Main, "document.title")
            .wait()
            .map(|v| v.as_display_string())
    })
    .join()
    .map_err(|_| "eval thread panicked")??;
    assert_eq!(title_a, "Site A");
    assert_eq!(
        view_b
            .evaluate(ScriptWorld::Main, "document.title")
            .wait()?
            .as_display_string(),
        "Site B"
    );

    // Real non-blank CPU frames arrived through FrameSink.
    let frame_a = sink_a
        .frames
        .lock()
        .map_err(|_| "sink A poisoned")?
        .last()
        .cloned()
        .ok_or("site A produced no frame")?;
    assert_eq!(frame_a.width, 320);
    assert_eq!(frame_a.height, 240);
    assert!(non_uniform_pixels(&frame_a), "site A frame must be painted");

    exercise_spec21_apis(&engine, &partition, &view_a)?;

    // Crash containment: killing site A's OS child leaves site B alive and responsive.
    let status = Command::new("kill")
        .args(["-9", &pid_a.to_string()])
        .status()?;
    assert!(status.success());
    assert_eq!(
        view_b
            .evaluate(ScriptWorld::Main, "document.title")
            .wait()?
            .as_display_string(),
        "Site B"
    );

    view_a.close()?;
    view_b.close()?;
    engine.shutdown()?;
    Ok(())
}
