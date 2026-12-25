//! Loopback servers, sinks and engines for the runtime tests.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ae_browser::contract::{
    AsyncEngine, AsyncStoragePartition, AsyncViewDelegate, AsyncWebView, AudioTap,
    DefaultAsyncDelegate, DeliveredFrame, ExtensionManifest, FramePayload, FrameSink, HostSurface,
    NavigationRequest, PartitionSpec, ScriptWorld,
};
use ae_browser::{BrowserRuntime, BrowserRuntimeConfig};

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;
pub(crate) const fn headless() -> HostSurface {
    HostSurface::Headless {
        width: 200,
        height: 150,
    }
}

#[derive(Debug)]
pub(crate) struct Silence;

impl AudioTap for Silence {
    fn on_pcm_f32(&self, _sample_rate_hz: u32, _channels: u16, _samples: &[f32]) {}
}

pub(crate) fn extension() -> ExtensionManifest {
    ExtensionManifest {
        name: "Example".to_owned(),
        version: "1".to_owned(),
        permissions: Vec::new(),
    }
}

#[derive(Debug, Default)]
pub(crate) struct Sink(Mutex<Option<DeliveredFrame>>);

impl Sink {
    pub(crate) fn last(&self) -> Result<DeliveredFrame, Box<dyn std::error::Error>> {
        let frame = self.0.lock().map_err(|_| "sink poisoned")?.clone();
        Ok(frame.ok_or("no frame")?)
    }
}

impl FrameSink for Sink {
    fn on_frame(&self, frame: DeliveredFrame) {
        if let Ok(mut last) = self.0.lock() {
            *last = Some(frame);
        }
    }
}

pub(crate) fn pixel(
    frame: &DeliveredFrame,
    x: usize,
    y: usize,
) -> Result<[u8; 3], Box<dyn std::error::Error>> {
    let FramePayload::CpuRgba8 { bytes, stride } = &frame.payload else {
        return Err("not a CPU frame".into());
    };
    let at = y * stride + x * 4;
    let rgb = bytes.get(at..at + 3).ok_or("pixel outside the frame")?;
    Ok([rgb[0], rgb[1], rgb[2]])
}

pub(crate) struct Fixture {
    pub(crate) engine: AsyncEngine,
    pub(crate) partition: AsyncStoragePartition,
}

impl Fixture {
    pub(crate) fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let executable = std::env::current_exe()?;
        let renderer: PathBuf = executable
            .ancestors()
            .skip(1)
            .map(|dir| dir.join("ae-renderer"))
            .find(|candidate| candidate.is_file())
            .ok_or("ae-renderer is not built")?;
        let engine = AsyncEngine::new(BrowserRuntime::start(BrowserRuntimeConfig::new(renderer))?);
        let partition = engine.partition(PartitionSpec::ephemeral("test"))?;
        Ok(Self { engine, partition })
    }

    pub(crate) fn view_with(
        &self,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
    ) -> Result<(AsyncWebView, Arc<Sink>), Box<dyn std::error::Error>> {
        let sink = Arc::new(Sink::default());
        let view = self
            .partition
            .create_view(surface, delegate, sink.clone())?;
        Ok((view, sink))
    }

    pub(crate) fn view(&self) -> Result<(AsyncWebView, Arc<Sink>), Box<dyn std::error::Error>> {
        self.view_with(headless(), Arc::new(DefaultAsyncDelegate))
    }
}

/// Runs `work` on a thread of its own, so that a runtime that hangs fails the
/// test instead of stopping it.
pub(crate) fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Box<dyn std::error::Error>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    Ok(receiver
        .recv_timeout(limit)
        .map_err(|_| format!("no answer within {limit:?}"))?)
}

pub(crate) fn navigate(view: &AsyncWebView, url: &str) -> TestResult {
    let pending = view.navigate(NavigationRequest::get(url));
    within(Duration::from_secs(60), move || pending.wait())??;
    Ok(())
}

pub(crate) fn evaluate(
    view: &AsyncWebView,
    source: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let pending = view.evaluate(ScriptWorld::Main, source);
    let value = within(Duration::from_secs(30), move || pending.wait())??;
    Ok(value.as_display_string())
}

pub(crate) struct Response {
    status: &'static str,
    content_type: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    hold: Option<Arc<AtomicUsize>>,
}

impl Response {
    pub(crate) fn new(content_type: &'static str, body: &str) -> Self {
        Self {
            status: "200 OK",
            content_type,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            hold: None,
        }
    }

    pub(crate) fn html(body: &str) -> Self {
        Self::new("text/html; charset=utf-8", body)
    }

    /// A 40 by 40 image of one colour.
    pub(crate) fn png(rgba: [u8; 4]) -> Self {
        let pixels = rgba.repeat(40 * 40);
        Self {
            status: "200 OK",
            content_type: "image/bmp",
            headers: Vec::new(),
            body: bmp(40, 40, &pixels),
            hold: None,
        }
    }

    pub(crate) fn redirect(location: &str) -> Self {
        Self {
            status: "302 Found",
            content_type: "text/plain",
            headers: vec![("Location", location.to_owned())],
            body: Vec::new(),
            hold: None,
        }
    }

    pub(crate) fn missing() -> Self {
        Self {
            status: "404 Not Found",
            content_type: "text/plain",
            headers: Vec::new(),
            body: Vec::new(),
            hold: None,
        }
    }

    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }

    /// Sends headers without a body end, counting when the client hangs up.
    pub(crate) fn held(mut self, gone: Arc<AtomicUsize>) -> Self {
        self.hold = Some(gone);
        self
    }

    pub(crate) fn status(mut self, status: &'static str) -> Self {
        self.status = status;
        self
    }
}

/// A 24-bit bottom-up BMP of one colour per pixel.
fn bmp(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row = (width * 3).next_multiple_of(4);
    let size = 54 + row * height;
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54_u32.to_le_bytes());
    out.extend_from_slice(&40_u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&24_u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for line in rgba.chunks(width as usize * 4) {
        let start = out.len();
        for pixel in line.chunks(4) {
            out.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        out.resize(start + row as usize, 0);
    }
    out
}

/// An HTTP/1.1 server on the loopback interface.
pub(crate) struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    /// Methods of requests that arrived, with their paths.
    methods: Arc<Mutex<Vec<(String, String)>>>,
    /// Paths that arrived with a cookie.
    cookies: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub(crate) fn start(
        answer: impl Fn(&str) -> Response + Send + Sync + 'static,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let methods = Arc::new(Mutex::new(Vec::new()));
        let method_record = Arc::clone(&methods);
        let cookies = Arc::new(Mutex::new(Vec::new()));
        let cookie_record = Arc::clone(&cookies);
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let record = Arc::clone(&record);
                let method_record = Arc::clone(&method_record);
                let cookie_record = Arc::clone(&cookie_record);
                let answer = Arc::clone(&answer);
                std::thread::spawn(move || {
                    let text = read_request(&mut stream);
                    let mut words = text.split(' ');
                    let method = words.next().unwrap_or_default().to_owned();
                    let path = words.next().unwrap_or_default().to_owned();
                    if let Ok(mut seen) = record.lock() {
                        seen.push(path.clone());
                    }
                    if let Ok(mut seen) = method_record.lock() {
                        seen.push((method, path.clone()));
                    }
                    if text.to_ascii_lowercase().contains("\r\ncookie:")
                        && let Ok(mut cookies) = cookie_record.lock()
                    {
                        cookies.push(path.clone());
                    }
                    let response = answer(&path);
                    let holds_body = response.hold.is_some();
                    let mut head = format!(
                        "HTTP/1.1 {}\r\nContent-Type: {}\r\nConnection: close\r\n",
                        response.status, response.content_type,
                    );
                    if !holds_body {
                        let _ = write!(head, "Content-Length: {}\r\n", response.body.len());
                    }
                    for (name, value) in &response.headers {
                        // Writing to a string cannot fail.
                        let _ = write!(head, "{name}: {value}\r\n");
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes());
                    if let Some(gone) = response.hold {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                        if stream.read(&mut [0; 64]).unwrap_or(0) == 0 {
                            gone.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        let _ = stream.write_all(&response.body);
                    }
                });
            }
        });
        Ok(Self {
            port,
            seen,
            methods,
            cookies,
        })
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub(crate) fn sent_cookie(&self, path: &str) -> bool {
        self.cookies
            .lock()
            .is_ok_and(|paths| paths.iter().any(|request| request == path))
    }

    pub(crate) fn saw(&self, path: &str) -> bool {
        self.seen
            .lock()
            .is_ok_and(|seen| seen.iter().any(|request| request == path))
    }

    pub(crate) fn saw_method(&self, method: &str, path: &str) -> bool {
        self.methods.lock().is_ok_and(|seen| {
            seen.iter()
                .any(|(seen_method, seen_path)| seen_method == method && seen_path == path)
        })
    }
}

/// The request head, after its body has been taken off the socket too.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut received = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        received.extend_from_slice(&chunk[..read]);
        let Some(end) = received.windows(4).position(|part| part == b"\r\n\r\n") else {
            if read == 0 {
                break;
            }
            continue;
        };
        let head = String::from_utf8_lossy(&received[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if received.len() >= end + 4 + length || read == 0 {
            received.truncate(end + 2);
            break;
        }
    }
    String::from_utf8_lossy(&received).into_owned()
}
