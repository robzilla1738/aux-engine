//! Guarding tests for always-on per-page phase tracing: schema, all required
//! phases, and monotonic timings on both offline and real HTTP page loads, plus
//! the CLI JSON receipt.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ae_base::phase_trace::Phase;
use ae_shell_headless::render::{RenderOptions, render_html, render_url};

type TestError = Box<dyn std::error::Error>;

const REQUIRED_PHASES: [&str; 14] = [
    "dns",
    "connect",
    "tls",
    "fetch",
    "parse",
    "script_compile",
    "script_run",
    "style",
    "layout",
    "paint",
    "raster",
    "ipc",
    "idle_wait",
    "fetch_wait",
];

fn assert_receipt_schema(json: &str) -> Result<(), String> {
    if !json.contains("\"schema\":\"aux-engine/phase-trace@1\"") {
        return Err(format!("schema missing: {json}"));
    }
    for name in REQUIRED_PHASES {
        if !json.contains(&format!("\"{name}\":{{\"count\":")) {
            return Err(format!("phase {name} missing: {json}"));
        }
    }
    for field in [
        "\"spans\":[",
        "\"marks\":{",
        "\"timings\":{",
        "\"first_paint_ns\":",
        "\"lcp_ns\":",
        "\"load_ns\":",
        "\"lcp_area_px2\":",
    ] {
        if !json.contains(field) {
            return Err(format!("field {field} missing: {json}"));
        }
    }
    Ok(())
}

fn assert_core_phases(trace: &ae_base::phase_trace::PhaseTrace) -> Result<(), String> {
    for phase in [
        Phase::Parse,
        Phase::ScriptCompile,
        Phase::ScriptRun,
        Phase::Style,
        Phase::Layout,
        Phase::Paint,
        Phase::Raster,
        Phase::IdleWait,
    ] {
        if trace.phase_count(phase) == 0 {
            return Err(format!("phase {} was not recorded", phase.name()));
        }
    }
    for span in &trace.spans {
        if span.end_ns() > trace.total_ns {
            return Err(format!(
                "span {}/{} ends after total {}",
                span.phase.name(),
                span.end_ns(),
                trace.total_ns
            ));
        }
    }
    let total = trace.total_ns;
    if total == 0 {
        return Err("trace total duration was zero".to_owned());
    }
    let first_paint = trace
        .first_paint_ns()
        .ok_or_else(|| "first paint missing".to_owned())?;
    let load = trace
        .load_ns()
        .ok_or_else(|| "load mark missing".to_owned())?;
    if first_paint > total || load > total {
        return Err(format!(
            "timing exceeds total: first_paint={first_paint} load={load} total={total}"
        ));
    }
    if trace.lcp_area_px2.is_none() || trace.lcp_ns().is_none() {
        return Err("LCP candidate/timing missing".to_owned());
    }
    Ok(())
}

#[test]
fn offline_render_records_phases_timings_and_json_receipt() -> Result<(), TestError> {
    let html = "<!doctype html><html><head><style>\
        html,body{margin:0} h1{font-size:32px;color:#123456}\
        </style></head><body><h1>Trace heading</h1>\
        <script>document.body.style.backgroundColor = '#eeeeee';</script>\
        <p>Trace paragraph for layout and paint coverage.</p></body></html>";
    let page = render_html(html, &RenderOptions::new(320.0))?;
    let trace = &page.phase_trace;
    assert_core_phases(trace)?;
    let json = trace.to_json();
    assert_receipt_schema(&json)?;
    assert!(json.contains("\"page_url\":null"));
    assert!(trace.phase_total_ns(Phase::Parse) > 0);
    assert!(trace.phase_total_ns(Phase::ScriptCompile) > 0);
    assert!(trace.phase_total_ns(Phase::ScriptRun) > 0);
    assert!(trace.phase_total_ns(Phase::Style) > 0);
    assert!(trace.phase_total_ns(Phase::Layout) > 0);
    assert!(trace.phase_total_ns(Phase::Paint) > 0);
    assert!(trace.phase_total_ns(Phase::Raster) > 0);
    let load = trace.mark_time_ns("load").ok_or("load mark missing")?;
    let first_paint = trace
        .mark_time_ns("first_paint")
        .ok_or("paint mark missing")?;
    assert!(
        first_paint >= load,
        "snapshot paint must follow the load event: {first_paint} < {load}"
    );
    Ok(())
}

#[test]
fn http_page_records_network_and_render_phases() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert("/index.html".to_owned(), reply(
        200,
        "text/html",
        b"<!doctype html><html><head><link rel=stylesheet href=\"style.css\"></head><body><h1>Trace HTTP</h1><script src=\"app.js\"></script><p>Body text.</p></body></html>",
    ));
    files.insert(
        "/style.css".to_owned(),
        reply(
            200,
            "text/css",
            b"html,body{margin:0} h1{font-size:28px;color:#0044cc}",
        ),
    );
    files.insert(
        "/app.js".to_owned(),
        reply(
            200,
            "text/javascript",
            b"document.body.style.backgroundColor = '#f0f0f0';",
        ),
    );
    let site = Site::start(files)?;
    let page = render_url(&site.url("/index.html"), &RenderOptions::new(320.0))?;
    let trace = &page.phase_trace;
    assert_core_phases(trace)?;
    for phase in [Phase::Dns, Phase::Connect, Phase::Fetch] {
        assert!(
            trace.phase_count(phase) >= 1,
            "phase {} missing from HTTP trace",
            phase.name()
        );
        assert!(trace.phase_total_ns(phase) > 0);
    }
    assert_eq!(
        trace.page_url.as_deref(),
        Some(site.url("/index.html").as_str())
    );
    let json = trace.to_json();
    assert_receipt_schema(&json)?;
    assert!(json.contains("\"page_url\":\"http://127.0.0.1:"));
    assert!(json.contains("\"dns\":{\"count\":"));
    assert!(json.contains("\"fetch\":{\"count\":"));
    Ok(())
}

#[test]
fn cli_emits_per_page_trace_json_receipt() -> Result<(), TestError> {
    let temp = std::env::temp_dir();
    let id = std::process::id();
    let input = temp.join(format!("ae-trace-{id}.html"));
    let output = temp.join(format!("ae-trace-{id}.png"));
    let trace_path = temp.join(format!("ae-trace-{id}.trace.json"));
    let report_path = temp.join(format!("ae-trace-{id}.report.json"));
    std::fs::write(
        &input,
        "<!doctype html><html><body><h1>CLI trace</h1><script>window.x=1;</script></body></html>",
    )?;
    let status = Command::new(env!("CARGO_BIN_EXE_ae-shell-headless"))
        .arg("render")
        .arg(&input)
        .arg(&output)
        .arg("--width")
        .arg("200")
        .arg("--height")
        .arg("120")
        .arg("--trace")
        .arg(&trace_path)
        .arg("--report")
        .arg(&report_path)
        .output()?;
    let trace_json = std::fs::read_to_string(&trace_path).unwrap_or_default();
    let report_json = std::fs::read_to_string(&report_path).unwrap_or_default();
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&trace_path);
    let _ = std::fs::remove_file(&report_path);
    assert!(
        status.status.success(),
        "render failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_receipt_schema(&trace_json)?;
    assert!(trace_json.contains("\"paint\":{\"count\":1"));
    assert!(report_json.contains("\"phase_trace\":{\"schema\":\"aux-engine/phase-trace@1\""));
    Ok(())
}

struct Reply {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

fn reply(status: u16, content_type: &str, body: &[u8]) -> Reply {
    Reply {
        status,
        content_type: content_type.to_owned(),
        body: body.to_vec(),
    }
}

struct Site {
    address: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Site {
    fn start(files: HashMap<String, Reply>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let files = Arc::new(Mutex::new(files));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_files = Arc::clone(&files);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !thread_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let _ = socket.set_nonblocking(false);
                        let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = socket.set_write_timeout(Some(Duration::from_secs(2)));
                        let head = read_head(&mut socket);
                        let target = head
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .split('?')
                            .next()
                            .unwrap_or("/")
                            .to_owned();
                        let response = thread_files
                            .lock()
                            .ok()
                            .and_then(|guard| {
                                guard.get(&target).map(|r| Reply {
                                    status: r.status,
                                    content_type: r.content_type.clone(),
                                    body: r.body.clone(),
                                })
                            })
                            .unwrap_or_else(|| reply(404, "text/plain", b"missing"));
                        let _ = write_reply(&mut socket, &response);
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
            handle: Some(handle),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_head(socket: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while buffer.len() < 65_536 {
        if socket.read(&mut byte).ok() != Some(1) {
            break;
        }
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn write_reply(socket: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} OK\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        reply.status,
        reply.content_type,
        reply.body.len()
    );
    socket.write_all(head.as_bytes())?;
    socket.write_all(&reply.body)?;
    socket.flush()
}
