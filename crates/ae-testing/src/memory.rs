//! Real multi-tab memory lab: whole-browser PSS over the live process tree.
//!
//! Spec: Aux Engine SPEC §1 (per-tab and multi-tab RSS at or below 70% of
//! Chromium with full strict site isolation) and roadmap §9.1 item 8 (memory
//! is PSS over the full process tree, `smaps_rollup` on Linux and `footprint`
//! on macOS, at fixed tab counts after a settle).
//!
//! The lab launches the shipping multi-process browser (`ae-shell perf-lab`)
//! as a separate OS process with N real kernel tabs, each loading a fixture
//! page over HTTP through the network loader and compositing a first frame.
//! It settles by event (consecutive PSS samples inside a stability band, not
//! a fixed sleep), then sums proportional-set-size over the whole process
//! tree so shared pages are counted fairly. The pinned Chrome is driven the
//! same way through the TRUTH-06 `WebDriver` client path (`chromedriver`), and
//! its tree is measured with the same sampler.
//!
//! The gate's negative control has the browser keep one more live document for
//! every tab (`leak` on the lab protocol): a measurement that cannot see those
//! documents is broken, so the gate must turn red under the leak.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ae_specgen::{JsonValue, escape_json_string, parse_json};

/// Tab counts of the memory lab (roadmap TRUTH-16: 1, 10 and 50 real tabs).
pub const MEMORY_TAB_COUNTS: [usize; 3] = [1, 10, 50];

/// PSS ratio budget: Aux Engine must be at or below 70% of Chromium.
pub const MEMORY_RATIO_BUDGET: f64 = 0.70;

/// Memory left to the rest of the host while tabs open.
const HOST_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;

/// Default per-tab article content target in bytes, built inside the tab's
/// renderer by the fixture page's `__aePerfLabGrow` hook.
pub const FIXTURE_PAGE_BYTES: usize = 4 * 1024 * 1024;

/// Per-tab marginal PSS budget for the absolute gate condition, in bytes.
///
/// The target, not a description of any run. It was set from a first lab run
/// whose page content sat in a detached element, never laid out or painted,
/// at 52 MiB a tab; with the content laid out the engine is far above it (see
/// the committed evidence). Rebasing it is its own commit with the
/// measurement attached, never part of an engine change.
pub const AUX_PER_TAB_PSS_BUDGET_BYTES: u64 = 60 * 1024 * 1024;

/// Same-site tabs the lab puts in one storage partition, and so in one
/// renderer process.
///
/// A workaround: one renderer holds at most 16 live views.
pub const LAB_TABS_PER_PARTITION: usize = 12;

/// Engine limits the memory lab works around, written into the report and the
/// receipt. Delete an entry together with its workaround.
pub const MEMORY_LAB_WORKAROUNDS: [&str; 2] = [
    "tabs are spread 12 to a storage partition: one renderer holds at most 16 live views",
    "page content is built by script after load: large document markup cannot be loaded",
];

/// Memory lab failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    /// Harness, spawn, protocol, or parse failure.
    Harness(String),
    /// The measured tree never entered the stability band.
    Unsettled(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(message) => write!(f, "memory lab: {message}"),
            Self::Unsettled(message) => write!(f, "memory lab did not settle: {message}"),
        }
    }
}

impl std::error::Error for MemoryError {}

fn harness(message: impl Into<String>) -> MemoryError {
    MemoryError::Harness(message.into())
}

// ---------------------------------------------------------------------------
// Fixture page and server
// ---------------------------------------------------------------------------

/// Builds the deterministic article fixture page.
///
/// The markup itself stays small (see [`MEMORY_LAB_WORKAROUNDS`]), so the
/// page carries a `window.__aePerfLabGrow` hook that builds roughly
/// `target_bytes` of article DOM inside the tab's own renderer when the lab
/// sends `grow`. The content is attached at the top of the article, so it is
/// laid out and painted like any page content. The build is seeded from the
/// tab's `seed` query parameter and deterministic, so each tab holds its own
/// distinct content and both browsers hold identical per-tab bytes.
#[must_use]
pub fn fixture_page_html(target_bytes: usize) -> String {
    let mut html = String::with_capacity(4096);
    html.push_str(
        "<!DOCTYPE html><html><head><title>memory lab fixture</title>\
         <style>article{margin:0 auto;max-width:60em}p{line-height:1.5}</style>\
         </head><body><article id=\"content\"><h1>memory lab article</h1>",
    );
    for paragraph in 0..8 {
        let _ = write!(
            html,
            "<p>seed paragraph {paragraph} with <em>inline</em> \
             and <a href=\"#content\">linked</a> text.</p>"
        );
    }
    html.push_str("</article><script>");
    // One `__aePerfLabGrow()` call builds at most one slice, so each renderer
    // evaluation stays far inside the kernel's request deadline; the lab
    // calls it until `__aePerfLabBuilt` reaches `__aePerfLabTarget`.
    let _ = write!(
        html,
        "window.__aePerfLabTarget = {target_bytes};\
         window.__aePerfLabBuilt = 0;\
         window.__aePerfLabSeed = (function () {{\
           var query = String((window.location && window.location.search) || '');\
           var at = query.indexOf('seed=');\
           var seed = at >= 0 ? Math.floor(Number(query.slice(at + 5))) : 0;\
           return seed > 0 ? seed : 1234567;\
         }})();\
         window.__aePerfLabStore = document.createElement('div');\
         document.getElementById('content').insertBefore(\
           window.__aePerfLabStore, document.getElementById('content').firstChild);\
         window.__aePerfLabGrow = function () {{\
         var slice = 0;\
         var store = window.__aePerfLabStore;\
         while (slice < 262144 && window.__aePerfLabBuilt < window.__aePerfLabTarget) {{\
           var parts = [];\
           for (var i = 0; i < 480; i++) {{\
             window.__aePerfLabSeed = (window.__aePerfLabSeed * 48271) % 2147483647;\
             parts.push('w' + window.__aePerfLabSeed.toString(16));\
           }}\
           var words = parts.join(' ');\
           var p = document.createElement('p');\
           p.appendChild(document.createTextNode(words));\
           store.appendChild(p);\
           slice += words.length;\
           window.__aePerfLabBuilt += words.length;\
         }}\
         return String(window.__aePerfLabBuilt);\
         }};\
         window.__aePerfLabTintLast = function () {{\
         var last = window.__aePerfLabStore.lastChild;\
         if (!last) {{ return '0'; }}\
         last.style.color = '#0180ff';\
         return String(Math.round(window.scrollY + last.getBoundingClientRect().bottom));\
         }};\
         window.__aePerfLabUntint = function () {{\
         window.__aePerfLabStore.lastChild.style.color = '';\
         return '1';\
         }};"
    );
    html.push_str("</script></body></html>");
    html
}

/// A tiny threaded HTTP/1.1 server that serves fixed pages to the browsers
/// under measurement. Exact-path GETs answer 200; anything else answers 404.
#[derive(Debug)]
pub struct FixtureServer {
    port: u16,
    stop: Sender<()>,
    join: Option<JoinHandle<()>>,
}

impl FixtureServer {
    /// Starts the server on an ephemeral loopback port.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] when the socket cannot be bound.
    pub fn start(pages: Vec<(String, String)>) -> Result<Self, MemoryError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|error| harness(format!("bind fixture server: {error}")))?;
        let port = listener
            .local_addr()
            .map_err(|error| harness(format!("fixture server address: {error}")))?
            .port();
        let (stop, stop_rx) = channel::<()>();
        let routes: BTreeMap<String, String> = pages.into_iter().collect();
        let join = std::thread::Builder::new()
            .name("memlab-fixture-server".to_owned())
            .spawn(move || serve_fixtures(&listener, &routes, &stop_rx))
            .map_err(|error| harness(format!("spawn fixture server: {error}")))?;
        Ok(Self {
            port,
            stop,
            join: Some(join),
        })
    }

    /// Absolute URL of `path` on this server.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        // Unblock the accept loop so the thread observes the stop signal.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn serve_fixtures(listener: &TcpListener, routes: &BTreeMap<String, String>, stop: &Receiver<()>) {
    for stream in listener.incoming() {
        if stop.try_recv().is_ok() {
            return;
        }
        let Ok(stream) = stream else { continue };
        let _ = answer_fixture_request(stream, routes);
    }
}

fn answer_fixture_request(
    stream: TcpStream,
    routes: &BTreeMap<String, String>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Drain the header block so keep-alive clients see a clean response.
    let mut header = String::new();
    while reader.read_line(&mut header)? > 2 {
        header.clear();
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    // Tabs carry a per-tab `seed` query so their content differs; the route
    // is the path alone.
    let path = target.split('?').next().unwrap_or("/");
    let mut stream = reader.into_inner();
    if let Some(body) = routes.get(path) {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(body.as_bytes())?;
    } else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    stream.flush()
}

// ---------------------------------------------------------------------------
// Process-tree PSS
// ---------------------------------------------------------------------------

/// Returns `root` plus every live descendant process id.
///
/// # Errors
/// Returns [`MemoryError::Harness`] when the process table cannot be read.
pub fn process_tree_pids(root: u32) -> Result<Vec<u32>, MemoryError> {
    #[cfg(target_os = "linux")]
    {
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let entries =
            std::fs::read_dir("/proc").map_err(|error| harness(format!("read /proc: {error}")))?;
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            if let Some(parent) = parse_stat_ppid(&stat) {
                children.entry(parent).or_default().push(pid);
            }
        }
        let mut tree = vec![root];
        let mut queue = vec![root];
        while let Some(pid) = queue.pop() {
            if let Some(kids) = children.get(&pid) {
                for &kid in kids {
                    tree.push(kid);
                    queue.push(kid);
                }
            }
        }
        tree.sort_unstable();
        tree.dedup();
        Ok(tree)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut tree = vec![root];
        let mut queue = vec![root];
        while let Some(pid) = queue.pop() {
            let output = Command::new("pgrep")
                .arg("-P")
                .arg(pid.to_string())
                .output()
                .map_err(|error| harness(format!("pgrep -P {pid}: {error}")))?;
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                if let Ok(kid) = line.trim().parse::<u32>() {
                    tree.push(kid);
                    queue.push(kid);
                }
            }
        }
        tree.sort_unstable();
        tree.dedup();
        Ok(tree)
    }
}

/// Whether `pid`, still listed in the tree, has ended and only awaits its
/// parent. Without `/proc` the tree walk is the whole check.
fn has_exited(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
            stat.rsplit_once(')').is_some_and(|(_, rest)| {
                matches!(rest.trim_start().chars().next(), Some('Z' | 'X'))
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

/// Parses the parent pid out of a `/proc/<pid>/stat` line.
///
/// The second field (`comm`) may contain spaces and parentheses, so fields
/// are counted from the last `)`.
#[must_use]
pub fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse::<u32>().ok()
}

/// Sums proportional set size in bytes over `root` and every descendant.
///
/// Linux reads `Pss:` from `/proc/<pid>/smaps_rollup`, so shared pages are
/// charged fractionally across the tree. macOS sums the `phys_footprint`
/// reported by `footprint` per process. A process that exits mid-walk
/// contributes zero.
///
/// # Errors
/// Returns [`MemoryError::Harness`] when no process in the tree could be
/// measured, or the platform reports memory in a shape the lab cannot parse.
pub fn process_tree_pss_bytes(root: u32) -> Result<u64, MemoryError> {
    let pids = process_tree_pids(root)?;
    let mut total: u64 = 0;
    let mut measured = 0usize;
    for pid in pids {
        match process_pss_bytes(pid) {
            Ok(Some(bytes)) => {
                total = total.saturating_add(bytes);
                measured += 1;
            }
            Ok(None) => {}
            Err(error) => return Err(error),
        }
    }
    if measured == 0 {
        return Err(harness(format!(
            "no process in the tree rooted at {root} could be measured"
        )));
    }
    Ok(total)
}

/// Reads a non-dumpable process's `smaps_rollup` through passwordless
/// `sudo -n` (Linux only); `Ok(None)` when the process is gone.
#[cfg(target_os = "linux")]
fn read_smaps_rollup_as_root(pid: u32) -> Result<Option<String>, MemoryError> {
    let output = Command::new("sudo")
        .args(["-n", "cat", &format!("/proc/{pid}/smaps_rollup")])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| harness(format!("sudo -n cat smaps_rollup of {pid}: {error}")))?;
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
        return Ok(None);
    }
    Err(harness(format!(
        "pid {pid} is non-dumpable (sandboxed) and the root fallback failed: {}; \
         the lab host needs passwordless sudo to read sandboxed process memory",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

/// PSS of one process in bytes; `None` when the process is already gone.
fn process_pss_bytes(pid: u32) -> Result<Option<u64>, MemoryError> {
    #[cfg(target_os = "linux")]
    {
        let rollup = match std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            // A sandboxed child (renderer, decoder, storage) clears its
            // dumpable flag, which correctly gates its smaps behind ptrace
            // access: the lab host reads it as root. Silently undercounting
            // the heaviest processes is never an option, so when the root
            // read also fails the sampler errors loudly.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                match read_smaps_rollup_as_root(pid)? {
                    Some(text) => text,
                    None => return Ok(None),
                }
            }
            // A kernel thread or a process in teardown briefly answers ESRCH
            // as InvalidInput/Other; treat an unreadable rollup of a live pid
            // as an error only when the pid still exists.
            Err(error) => {
                if std::path::Path::new(&format!("/proc/{pid}")).exists() {
                    return Err(harness(format!("read smaps_rollup of {pid}: {error}")));
                }
                return Ok(None);
            }
        };
        for line in rollup.lines() {
            if let Some(rest) = line.strip_prefix("Pss:") {
                let kb = rest
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| harness(format!("unparsable Pss line for {pid}: {line:?}")))?;
                return Ok(Some(kb.saturating_mul(1024)));
            }
        }
        Err(harness(format!("smaps_rollup of {pid} has no Pss line")))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = Command::new("footprint")
            .arg("-p")
            .arg(pid.to_string())
            .output()
            .map_err(|error| harness(format!("footprint -p {pid}: {error}")))?;
        if !output.status.success() {
            // The process is gone, or footprint cannot see it.
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        parse_footprint_bytes(&text)
            .map(Some)
            .ok_or_else(|| harness(format!("unparsable footprint output for {pid}")))
    }
}

/// Parses the `phys_footprint` figure out of `footprint(1)` output.
#[must_use]
pub fn parse_footprint_bytes(text: &str) -> Option<u64> {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("phys_footprint") && !lower.contains("phys footprint") {
            continue;
        }
        let mut tokens = lower.split_whitespace().peekable();
        while let Some(token) = tokens.next() {
            let Ok(value) = token.parse::<f64>() else {
                continue;
            };
            let unit = tokens.peek().copied().unwrap_or("");
            let scale = match unit {
                "kb" => 1024.0,
                "mb" => 1024.0 * 1024.0,
                "gb" => 1024.0 * 1024.0 * 1024.0,
                _ => 1.0,
            };
            let bytes = value * scale;
            if bytes.is_finite() && (0.0..1.0e18).contains(&bytes) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                return Some(bytes as u64);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Host interference (hypervisor steal, scheduler run delay)
// ---------------------------------------------------------------------------

/// Cumulative host CPU steal ticks from `/proc/stat` (`None` off Linux).
///
/// Cloud hypervisors take 0% to over 30% of CPU away as steal. The labs
/// record it, and the startup gate reads it between launches to tell the
/// host's disturbance from the browser's own.
#[must_use]
pub fn host_steal_ticks() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let cpu = stat.lines().find(|line| line.starts_with("cpu "))?;
        // cpu user nice system idle iowait irq softirq steal guest guest_nice
        cpu.split_whitespace().nth(8)?.parse::<u64>().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// A process's cumulative scheduler run delay in nanoseconds, from
/// `/proc/<pid>/schedstat` field 2 (`None` off Linux or once it exited).
#[must_use]
pub fn process_run_delay_ns(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let schedstat = std::fs::read_to_string(format!("/proc/{pid}/schedstat")).ok()?;
        schedstat.split_whitespace().nth(1)?.parse::<u64>().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

// ---------------------------------------------------------------------------
// Settle by event
// ---------------------------------------------------------------------------

/// Stability-band settle policy: the tree is settled once
/// `required_stable` consecutive samples stay within `band_ratio` (or
/// `band_floor_bytes`, whichever is larger) of the previous sample.
#[derive(Debug, Clone, Copy)]
pub struct SettleConfig {
    /// Delay between samples.
    pub interval: Duration,
    /// Relative stability band between consecutive samples.
    pub band_ratio: f64,
    /// Absolute stability band floor in bytes.
    pub band_floor_bytes: u64,
    /// Consecutive in-band samples required.
    pub required_stable: usize,
    /// Hard ceiling on the settle loop.
    pub timeout: Duration,
}

impl Default for SettleConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(250),
            band_ratio: 0.02,
            band_floor_bytes: 4 * 1024 * 1024,
            required_stable: 3,
            timeout: Duration::from_secs(120),
        }
    }
}

/// A settled PSS measurement with its full sample trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledPss {
    /// Final settled PSS in bytes.
    pub bytes: u64,
    /// Every sample taken, in order.
    pub samples: Vec<u64>,
}

/// Samples the tree until the stability band holds (settle by event).
///
/// # Errors
/// Returns [`MemoryError::Unsettled`] when the band never holds within the
/// timeout, and [`MemoryError::Harness`] when sampling fails.
pub fn settle_tree_pss(root: u32, config: &SettleConfig) -> Result<SettledPss, MemoryError> {
    let started = Instant::now();
    let mut samples = Vec::new();
    let mut stable = 0usize;
    loop {
        let sample = process_tree_pss_bytes(root)?;
        if let Some(&previous) = samples.last() {
            let band = band_bytes(previous, config);
            if sample.abs_diff(previous) <= band {
                stable += 1;
            } else {
                stable = 0;
            }
        }
        samples.push(sample);
        if stable >= config.required_stable {
            return Ok(SettledPss {
                bytes: sample,
                samples,
            });
        }
        if started.elapsed() > config.timeout {
            return Err(MemoryError::Unsettled(format!(
                "tree {root} still outside the band after {:?} ({} samples, last {})",
                config.timeout,
                samples.len(),
                sample
            )));
        }
        std::thread::sleep(config.interval);
    }
}

fn band_bytes(previous: u64, config: &SettleConfig) -> u64 {
    #[allow(clippy::cast_precision_loss, clippy::cast_sign_loss)]
    #[allow(clippy::cast_possible_truncation)]
    let relative = (previous as f64 * config.band_ratio).max(0.0) as u64;
    relative.max(config.band_floor_bytes)
}

// ---------------------------------------------------------------------------
// Aux browser session (ae-shell perf-lab)
// ---------------------------------------------------------------------------

/// Where the shipping browser binaries live.
#[derive(Debug, Clone)]
pub struct AuxBrowserConfig {
    /// `ae-shell` binary path.
    pub shell_bin: PathBuf,
    /// `ae-renderer` binary path.
    pub renderer_bin: PathBuf,
}

/// Locates a built workspace binary above the current executable.
///
/// # Errors
/// Returns [`MemoryError::Harness`] when the binary has not been built.
pub fn locate_workspace_binary(name: &str) -> Result<PathBuf, MemoryError> {
    let current =
        std::env::current_exe().map_err(|error| harness(format!("current executable: {error}")))?;
    for ancestor in current.ancestors().skip(1) {
        let direct = ancestor.join(name);
        if direct.is_file() {
            return Ok(direct);
        }
    }
    Err(harness(format!(
        "{name} binary not found above {}; build it first (cargo build -p {})",
        current.display(),
        if name == "ae-shell" {
            "ae-shell -p ae-renderer"
        } else {
            name
        }
    )))
}

/// A live `ae-shell perf-lab --hold` session with N presented tabs.
#[derive(Debug)]
pub struct AuxTabsSession {
    child: Child,
    lines: Receiver<std::io::Result<String>>,
    /// Shell (kernel) process id: the root of the measured tree.
    pub shell_pid: u32,
    /// Tabs reported ready.
    pub tabs: usize,
    /// Renderer process of each tab, as far as the browser named them.
    pub renderer_pids: Vec<u32>,
}

/// What the browser reported after building every tab's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrowReport {
    /// Content bytes built over all tabs.
    pub built_bytes: u64,
    /// Smallest height the built content was laid out at in any tab.
    pub laid_out_px: u64,
    /// Tabs whose pixels the built content changed.
    pub repainted: u64,
}

impl GrowReport {
    fn parse(line: &str) -> Option<Self> {
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix(name)?.parse::<u64>().ok())
        };
        Some(Self {
            built_bytes: field("built_bytes=")?,
            laid_out_px: field("laid_out_px=")?,
            repainted: field("repainted=")?,
        })
    }
}

/// Longest wait for one protocol line from the browser under test. A cap,
/// not a sleep: fifty tabs growing their content answer with one line.
const PROTOCOL_LINE_TIMEOUT: Duration = Duration::from_mins(30);

impl AuxTabsSession {
    /// Launches the shipping browser with `tabs` real tabs on `url` and waits
    /// for the ready event (every tab presented a first frame).
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on spawn or protocol failure.
    pub fn launch(config: &AuxBrowserConfig, url: &str, tabs: usize) -> Result<Self, MemoryError> {
        let mut child = Command::new(&config.shell_bin)
            .arg("perf-lab")
            .arg("--url")
            .arg(url)
            .arg("--tabs")
            .arg(tabs.to_string())
            .arg("--renderer")
            .arg(&config.renderer_bin)
            .arg("--tabs-per-partition")
            .arg(LAB_TABS_PER_PARTITION.to_string())
            .arg("--hold")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The browser's own diagnostics go straight to the lab log.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| harness(format!("spawn {}: {error}", config.shell_bin.display())))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| harness("browser stdout not captured"))?;
        let lines = spawn_line_reader(stdout);
        let shell_pid = child.id();
        let mut session = Self {
            child,
            lines,
            shell_pid,
            tabs: 0,
            renderer_pids: Vec::with_capacity(tabs),
        };
        loop {
            let line = session.await_line_with("perf-lab ")?;
            if line.starts_with("perf-lab ready ") {
                break;
            }
            if let Some((_, pid)) = line.rsplit_once("renderer_pid=")
                && let Ok(pid) = pid.trim().parse::<u32>()
            {
                session.renderer_pids.push(pid);
            }
        }
        session.tabs = tabs;
        Ok(session)
    }

    /// Reads protocol lines until one starts with `prefix`, returning it.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on timeout or closed stream.
    pub fn await_line_with(&mut self, prefix: &str) -> Result<String, MemoryError> {
        let deadline = Instant::now() + PROTOCOL_LINE_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(harness(format!("timed out waiting for {prefix:?}")));
            }
            match self.lines.recv_timeout(left) {
                Ok(Ok(line)) => {
                    if line.starts_with(prefix) {
                        return Ok(line);
                    }
                }
                Ok(Err(error)) => {
                    return Err(harness(format!("browser stdout failed: {error}")));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(harness(format!("timed out waiting for {prefix:?}")));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(harness(format!(
                        "browser exited before printing {prefix:?}"
                    )));
                }
            }
        }
    }

    /// Sends one protocol command line to the browser.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] when stdin is closed.
    pub fn send(&mut self, command: &str) -> Result<(), MemoryError> {
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| harness("browser stdin not captured"))?;
        writeln!(stdin, "{command}").map_err(|error| harness(format!("browser stdin: {error}")))?;
        stdin
            .flush()
            .map_err(|error| harness(format!("browser stdin: {error}")))
    }

    /// Builds the fixture article inside every tab's renderer through the
    /// page's `__aePerfLabGrow` hook.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on protocol failure, or when any tab
    /// built the content without laying it out and painting it.
    pub fn grow_content(&mut self) -> Result<GrowReport, MemoryError> {
        self.send("grow")?;
        let line = self.await_line_with("perf-lab grown ")?;
        let report = GrowReport::parse(&line)
            .ok_or_else(|| harness(format!("unparsable grow answer {line:?}")))?;
        if report.built_bytes == 0 {
            return Err(harness("fixture page built zero content bytes"));
        }
        if report.laid_out_px == 0 || report.repainted != self.tabs as u64 {
            return Err(harness(format!(
                "content was not laid out and painted in every tab: {line:?}"
            )));
        }
        Ok(report)
    }

    /// Has the browser keep one more live document for every tab (the gate's
    /// checked-in negative control).
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on protocol failure, or when the
    /// browser did not keep one document a tab.
    pub fn leak_one_document_per_tab(&mut self) -> Result<(), MemoryError> {
        self.send("leak")?;
        let line = self.await_line_with("perf-lab leaked ")?;
        let documents = line
            .rsplit_once("documents=")
            .and_then(|(_, count)| count.trim().parse::<usize>().ok());
        if documents == Some(self.tabs) {
            Ok(())
        } else {
            Err(harness(format!("not one leaked document a tab: {line:?}")))
        }
    }

    /// Confirms that every tab paints the last paragraph it built. It scrolls
    /// each tab there and back, so it runs after memory has been sampled.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on protocol failure, or when a tab's
    /// frame lacks the paragraph.
    pub fn check_last_painted(&mut self) -> Result<(), MemoryError> {
        self.send("check-last")?;
        let line = self.await_line_with("perf-lab checked ")?;
        let painted = line
            .rsplit_once("last_painted=")
            .and_then(|(_, count)| count.trim().parse::<usize>().ok());
        if painted == Some(self.tabs) {
            Ok(())
        } else {
            Err(harness(format!(
                "a tab did not paint its last paragraph: {line:?}"
            )))
        }
    }

    /// Confirms that the renderer of every tab is still running. A renderer
    /// that died takes its memory out of the tree, so a sample without this
    /// check reads a crash as a saving.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] naming a renderer that is gone.
    pub fn every_renderer_runs(&self) -> Result<(), MemoryError> {
        if self.renderer_pids.len() != self.tabs {
            return Err(harness(format!(
                "the browser named {} renderers for {} tabs",
                self.renderer_pids.len(),
                self.tabs
            )));
        }
        let tree = process_tree_pids(self.shell_pid)?;
        match self
            .renderer_pids
            .iter()
            .find(|pid| !tree.contains(pid) || has_exited(**pid))
        {
            Some(pid) => Err(harness(format!("renderer {pid} died during the run"))),
            None => Ok(()),
        }
    }

    /// Asks the browser to shut down cleanly and reaps the process.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] when the browser exits uncleanly.
    pub fn shutdown(mut self) -> Result<(), MemoryError> {
        self.send("exit")?;
        let status = self
            .child
            .wait()
            .map_err(|error| harness(format!("wait for browser: {error}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(harness(format!("browser exited with {status}")))
        }
    }
}

impl Drop for AuxTabsSession {
    fn drop(&mut self) {
        // Best effort: if shutdown() was not reached, do not leave a browser
        // tree running under the lab.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn spawn_line_reader(
    stdout: impl std::io::Read + Send + 'static,
) -> Receiver<std::io::Result<String>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("memlab-browser-stdout".to_owned())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let failed = line.is_err();
                if tx.send(line).is_err() || failed {
                    return;
                }
            }
        });
    rx
}

// ---------------------------------------------------------------------------
// Chrome session over the TRUTH-06 WebDriver path
// ---------------------------------------------------------------------------

/// Pinned Chrome driven through `chromedriver`.
#[derive(Debug, Clone)]
pub struct ChromeConfig {
    /// Chrome-for-Testing binary at the pinned build.
    pub chrome_bin: PathBuf,
    /// Matching `chromedriver` binary.
    pub chromedriver_bin: PathBuf,
    /// Run `--headless=new` (needed on display-less hosts; recorded in the
    /// receipt's reference flags, and such a run never backs a claim).
    pub headless: bool,
}

/// A live Chrome session with N tabs on the fixture URL.
#[derive(Debug)]
pub struct ChromeTabsSession {
    driver: Child,
    base_url: String,
    session_id: String,
    profile_dir: PathBuf,
    /// Root Chrome process id of the measured tree.
    pub chrome_pid: u32,
    /// Flags passed to Chrome, for the receipt.
    pub flags: Vec<String>,
}

impl ChromeTabsSession {
    /// Starts `chromedriver`, creates one session with a fresh profile, opens
    /// `tabs` tabs on `url`, and waits for every document to reach
    /// `readyState === "complete"` (settle by event).
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] on any driver or protocol failure.
    pub fn launch(config: &ChromeConfig, url: &str, tabs: usize) -> Result<Self, MemoryError> {
        let port = free_loopback_port()?;
        let driver = Command::new(&config.chromedriver_bin)
            .arg(format!("--port={port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // The driver's own diagnostics go straight to the lab log.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                harness(format!(
                    "spawn {}: {error}",
                    config.chromedriver_bin.display()
                ))
            })?;
        let base_url = format!("127.0.0.1:{port}");
        let mut session = Self {
            driver,
            base_url,
            session_id: String::new(),
            profile_dir: std::env::temp_dir()
                .join(format!("aux-memlab-chrome-{}-{port}", std::process::id())),
            chrome_pid: 0,
            flags: Vec::new(),
        };
        session.await_driver_ready()?;
        session.create_session(config)?;
        session.chrome_pid = find_pid_by_cmdline_marker(&session.profile_dir.to_string_lossy())?;
        session.open_tabs_and_load(url, tabs)?;
        Ok(session)
    }

    fn await_driver_ready(&self) -> Result<(), MemoryError> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok((status, body)) = webdriver_http(&self.base_url, "GET", "/status", None)
                && status == 200
                && body.contains("\"ready\"")
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(harness("chromedriver did not become ready in 30s"))
    }

    fn create_session(&mut self, config: &ChromeConfig) -> Result<(), MemoryError> {
        let mut args = vec![
            format!("--user-data-dir={}", self.profile_dir.display()),
            "--disable-field-trial-config".to_owned(),
        ];
        if config.headless {
            args.push("--headless=new".to_owned());
        }
        self.flags.clone_from(&args);
        let args_json: Vec<String> = args.iter().map(|a| escape_json_string(a)).collect();
        let payload = format!(
            "{{\"capabilities\":{{\"alwaysMatch\":{{\"browserName\":\"chrome\",\
             \"goog:chromeOptions\":{{\"binary\":{},\"args\":[{}]}}}}}}}}",
            escape_json_string(&config.chrome_bin.to_string_lossy()),
            args_json.join(",")
        );
        let value = self.call("POST", "/session", Some(&payload))?;
        let session_id = value
            .get("sessionId")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| harness("new session answer has no sessionId"))?;
        session_id.clone_into(&mut self.session_id);
        Ok(())
    }

    fn open_tabs_and_load(&mut self, url: &str, tabs: usize) -> Result<(), MemoryError> {
        for _ in 1..tabs {
            let session = self.session_id.clone();
            self.call(
                "POST",
                &format!("/session/{session}/window/new"),
                Some("{\"type\":\"tab\"}"),
            )?;
        }
        let session = self.session_id.clone();
        let handles = self.call("GET", &format!("/session/{session}/window/handles"), None)?;
        let handles: Vec<String> = handles
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|h| h.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if handles.len() != tabs {
            return Err(harness(format!(
                "expected {tabs} chrome windows, got {}",
                handles.len()
            )));
        }
        for (index, handle) in handles.iter().enumerate() {
            self.switch_window(handle)?;
            // The same per-tab deterministic seed scheme as the Aux side, so
            // both browsers hold identical per-tab content.
            let separator = if url.contains('?') { '&' } else { '?' };
            let tab_url = format!("{url}{separator}seed={}", 1_000_003 * (index + 1));
            let session = self.session_id.clone();
            self.call(
                "POST",
                &format!("/session/{session}/url"),
                Some(&format!("{{\"url\":{}}}", escape_json_string(&tab_url))),
            )?;
        }
        for handle in &handles {
            self.switch_window(handle)?;
            self.await_document_complete()?;
            self.grow_content()?;
        }
        Ok(())
    }

    /// Builds the fixture article in the current tab through the page's
    /// `__aePerfLabGrow` hook, slice by slice, so Chrome holds the same
    /// content as Aux.
    fn grow_content(&mut self) -> Result<(), MemoryError> {
        let target = self.execute_u64("return String(window.__aePerfLabTarget || 0)")?;
        if target == 0 {
            return Err(harness("chrome fixture page has no content target"));
        }
        let mut built: u64 = 0;
        loop {
            let now =
                self.execute_u64("return window.__aePerfLabGrow ? window.__aePerfLabGrow() : '0'")?;
            if now >= target {
                break;
            }
            if now <= built {
                return Err(harness(format!(
                    "chrome tab stopped building content at {now} of {target} bytes"
                )));
            }
            built = now;
        }
        // Force the same layout the Aux side reports.
        let height = self.execute_u64(
            "return String(window.__aePerfLabStore ? window.__aePerfLabStore.offsetHeight : 0)",
        )?;
        if height == 0 {
            return Err(harness("chrome tab built content it never laid out"));
        }
        Ok(())
    }

    /// Runs a synchronous script returning a numeric string.
    fn execute_u64(&mut self, script: &str) -> Result<u64, MemoryError> {
        let session = self.session_id.clone();
        let value = self.call(
            "POST",
            &format!("/session/{session}/execute/sync"),
            Some(&format!(
                "{{\"script\":{},\"args\":[]}}",
                escape_json_string(script)
            )),
        )?;
        value
            .as_str()
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or_else(|| harness(format!("script answered {value:?}, expected a length")))
    }

    fn switch_window(&mut self, handle: &str) -> Result<(), MemoryError> {
        let session = self.session_id.clone();
        self.call(
            "POST",
            &format!("/session/{session}/window"),
            Some(&format!("{{\"handle\":{}}}", escape_json_string(handle))),
        )?;
        Ok(())
    }

    fn await_document_complete(&mut self) -> Result<(), MemoryError> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let session = self.session_id.clone();
        while Instant::now() < deadline {
            let value = self.call(
                "POST",
                &format!("/session/{session}/execute/sync"),
                Some("{\"script\":\"return document.readyState\",\"args\":[]}"),
            )?;
            if value.as_str() == Some("complete") {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(harness("chrome tab never reached readyState complete"))
    }

    fn call(
        &mut self,
        method: &str,
        path: &str,
        payload: Option<&str>,
    ) -> Result<JsonValue, MemoryError> {
        let (status, body) = webdriver_http(&self.base_url, method, path, payload)?;
        let parsed = parse_json(&body)
            .map_err(|error| harness(format!("webdriver {path} answer: {error}")))?;
        if status != 200 {
            return Err(harness(format!(
                "webdriver {method} {path} answered {status}: {body}"
            )));
        }
        Ok(parsed.get("value").cloned().unwrap_or(JsonValue::Null))
    }

    /// Ends the session and stops `chromedriver`.
    ///
    /// # Errors
    /// Returns [`MemoryError::Harness`] when teardown fails.
    pub fn shutdown(mut self) -> Result<(), MemoryError> {
        let session = self.session_id.clone();
        let _ = self.call("DELETE", &format!("/session/{session}"), None);
        let _ = self.driver.kill();
        self.driver
            .wait()
            .map_err(|error| harness(format!("wait for chromedriver: {error}")))?;
        let _ = std::fs::remove_dir_all(&self.profile_dir);
        Ok(())
    }
}

impl Drop for ChromeTabsSession {
    fn drop(&mut self) {
        let _ = self.driver.kill();
        let _ = self.driver.wait();
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

fn free_loopback_port() -> Result<u16, MemoryError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| harness(format!("probe free port: {error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| harness(format!("probe free port: {error}")))?
        .port();
    drop(listener);
    Ok(port)
}

/// Finds the single process whose command line contains `marker`.
///
/// Used to locate the Chrome root process by its unique `--user-data-dir`
/// value; the earliest (lowest start time, approximated by lowest pid among
/// parents) matching process is the tree root.
fn find_pid_by_cmdline_marker(marker: &str) -> Result<u32, MemoryError> {
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut matches: Vec<(u32, u32)> = Vec::new();
            if let Ok(listing) = std::fs::read_dir("/proc") {
                for dir_entry in listing.flatten() {
                    let Ok(pid) = dir_entry.file_name().to_string_lossy().parse::<u32>() else {
                        continue;
                    };
                    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                        continue;
                    };
                    if String::from_utf8_lossy(&cmdline).contains(marker) {
                        let parent = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                            .ok()
                            .and_then(|stat| parse_stat_ppid(&stat))
                            .unwrap_or(0);
                        matches.push((pid, parent));
                    }
                }
            }
            // The root is the match whose parent is not itself a match.
            let pids: Vec<u32> = matches.iter().map(|(pid, _)| *pid).collect();
            if let Some((root, _)) = matches
                .iter()
                .find(|(_, parent)| !pids.contains(parent))
                .copied()
            {
                return Ok(root);
            }
            if Instant::now() > deadline {
                return Err(harness(format!(
                    "no process with {marker:?} on its command line"
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = Command::new("pgrep")
            .arg("-f")
            .arg(marker)
            .output()
            .map_err(|error| harness(format!("pgrep -f: {error}")))?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .min()
            .ok_or_else(|| harness(format!("no process with {marker:?} on its command line")))
    }
}

/// One plain HTTP/1.1 round trip to the local `WebDriver` endpoint.
///
/// The answer is framed by its `Content-Length` (the driver may ignore
/// `Connection: close` and keep the socket open, so reading to EOF would
/// hang until the socket timeout).
fn webdriver_http(
    base: &str,
    method: &str,
    path: &str,
    payload: Option<&str>,
) -> Result<(u16, String), MemoryError> {
    let mut stream = TcpStream::connect(base)
        .map_err(|error| harness(format!("connect webdriver {base}: {error}")))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(180)))
        .map_err(|error| harness(format!("webdriver socket: {error}")))?;
    let body = payload.unwrap_or("");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {base}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| harness(format!("webdriver write: {error}")))?;
    let mut raw: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| harness(format!("webdriver read: {error}")))?;
        if read == 0 {
            return Err(harness(format!(
                "webdriver closed mid-answer: {:?}",
                String::from_utf8_lossy(&raw)
            )));
        }
        raw.extend_from_slice(&chunk[..read]);
        if let Some(at) = find_header_end(&raw) {
            break at;
        }
        if raw.len() > 1 << 20 {
            return Err(harness("webdriver answer header never ended"));
        }
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| harness(format!("malformed webdriver status line: {head:?}")))?;
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while raw.len() < body_start + content_length {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| harness(format!("webdriver read: {error}")))?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    let body = String::from_utf8_lossy(&raw[body_start.min(raw.len())..]).into_owned();
    Ok((status, body))
}

/// Byte offset of the `CRLF CRLF` header terminator, when present.
fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|window| window == b"\r\n\r\n")
}

// ---------------------------------------------------------------------------
// Rows and the gate
// ---------------------------------------------------------------------------

/// One measured row: a browser tree at a tab count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    /// Live tabs in this row.
    pub tabs: usize,
    /// Settled whole-tree PSS in bytes.
    pub pss_bytes: u64,
    /// Every settle sample, in order.
    pub samples: Vec<u64>,
    /// Host CPU steal ticks taken by the hypervisor across this row's
    /// settle window, when the platform reports them (recorded so a
    /// disturbed host is visible in the evidence).
    pub steal_ticks: Option<u64>,
}

/// Measures the Aux shipping browser at `tabs` tabs on `url`.
///
/// With `leak_one_document_per_tab`, the negative control retains one extra
/// copy of the live document in every tab before the settled measurement.
///
/// # Errors
/// Returns [`MemoryError`] on launch, protocol, sampling, or settle failure.
pub fn measure_aux_tabs(
    config: &AuxBrowserConfig,
    url: &str,
    tabs: usize,
    settle: &SettleConfig,
    leak_one_document_per_tab: bool,
) -> Result<MemoryRow, MemoryError> {
    let steal_before = host_steal_ticks();
    let mut session = AuxTabsSession::launch(config, url, tabs)?;
    session.grow_content()?;
    if leak_one_document_per_tab {
        session.leak_one_document_per_tab()?;
    }
    let settled = settle_tree_pss(session.shell_pid, settle)?;
    session.every_renderer_runs()?;
    session.check_last_painted()?;
    session.shutdown()?;
    Ok(MemoryRow {
        tabs,
        pss_bytes: settled.bytes,
        samples: settled.samples,
        steal_ticks: steal_delta(steal_before),
    })
}

/// Measures the pinned Chrome at `tabs` tabs on `url` through `WebDriver`.
///
/// # Errors
/// Returns [`MemoryError`] on launch, protocol, sampling, or settle failure.
pub fn measure_chrome_tabs(
    config: &ChromeConfig,
    url: &str,
    tabs: usize,
    settle: &SettleConfig,
) -> Result<MemoryRow, MemoryError> {
    let steal_before = host_steal_ticks();
    let session = ChromeTabsSession::launch(config, url, tabs)?;
    let settled = settle_tree_pss(session.chrome_pid, settle)?;
    session.shutdown()?;
    Ok(MemoryRow {
        tabs,
        pss_bytes: settled.bytes,
        samples: settled.samples,
        steal_ticks: steal_delta(steal_before),
    })
}

/// Steal ticks taken since `before`, when both readings exist.
fn steal_delta(before: Option<u64>) -> Option<u64> {
    match (before, host_steal_ticks()) {
        (Some(start), Some(end)) => Some(end.saturating_sub(start)),
        _ => None,
    }
}

/// Memory the host can still give to a browser, or `None` where it does not
/// say. macOS reports only its size, of which a quarter is left out.
#[must_use]
pub fn host_room_bytes() -> Option<u64> {
    if cfg!(target_os = "linux") {
        let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        return kib.checked_mul(1024);
    }
    let output = Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    let size: u64 = String::from_utf8(output.stdout).ok()?.trim().parse().ok()?;
    Some(size / 4 * 3)
}

/// Refuses a tab count that the rows so far say the host cannot hold.
///
/// Opening it anyway ends with the kernel killing the browser, or the runner
/// that was to report the result.
///
/// # Errors
/// When the projected tree and [`HOST_RESERVE_BYTES`] do not fit in `room`.
pub fn check_host_room(
    rows: &[MemoryRow],
    tabs: usize,
    room: Option<u64>,
) -> Result<(), MemoryError> {
    let (Some(last), Some(room), Ok(per_tab)) = (rows.last(), room, marginal_pss_per_tab(rows))
    else {
        return Ok(());
    };
    let added = u64::try_from(tabs.saturating_sub(last.tabs)).unwrap_or(u64::MAX);
    let needed = last.pss_bytes.saturating_add(per_tab.saturating_mul(added));
    if needed.saturating_add(HOST_RESERVE_BYTES) <= room {
        return Ok(());
    }
    Err(harness(format!(
        "{tabs} tabs would need about {} MiB at {} MiB a tab, and the host has {} MiB",
        needed >> 20,
        per_tab >> 20,
        room >> 20
    )))
}

/// Largest marginal PSS per added tab across consecutive rows, in bytes.
///
/// # Errors
/// Returns [`MemoryError::Harness`] when fewer than two rows exist or rows
/// are not strictly increasing in tabs.
pub fn marginal_pss_per_tab(rows: &[MemoryRow]) -> Result<u64, MemoryError> {
    if rows.len() < 2 {
        return Err(harness("marginal PSS needs at least two rows"));
    }
    let mut worst: u64 = 0;
    for pair in rows.windows(2) {
        let (low, high) = (&pair[0], &pair[1]);
        if high.tabs <= low.tabs {
            return Err(harness("rows must be strictly increasing in tabs"));
        }
        let added_tabs =
            u64::try_from(high.tabs - low.tabs).map_err(|_| harness("tab count overflows u64"))?;
        let added_bytes = high.pss_bytes.saturating_sub(low.pss_bytes);
        worst = worst.max(added_bytes / added_tabs);
    }
    Ok(worst)
}

/// Memory gate verdict with each condition spelled out.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryGateVerdict {
    /// Worst marginal Aux PSS per tab, bytes.
    pub aux_marginal_per_tab: u64,
    /// Worst marginal Chrome PSS per tab, bytes, when Chrome was measured.
    pub chrome_marginal_per_tab: Option<u64>,
    /// Marginal per-tab budget condition (always evaluated).
    pub within_budget: bool,
    /// 70%-of-Chromium ratio condition (only when Chrome was measured).
    pub within_ratio: Option<bool>,
    /// Red when any evaluated condition failed.
    pub red: bool,
}

/// Evaluates the memory gate over settled rows.
///
/// # Errors
/// Returns [`MemoryError::Harness`] when marginals cannot be computed.
pub fn evaluate_memory_gate(
    aux_rows: &[MemoryRow],
    chrome_rows: Option<&[MemoryRow]>,
    budget_per_tab_bytes: u64,
) -> Result<MemoryGateVerdict, MemoryError> {
    let aux_marginal = marginal_pss_per_tab(aux_rows)?;
    let within_budget = aux_marginal <= budget_per_tab_bytes;
    let (chrome_marginal, within_ratio) = match chrome_rows {
        Some(rows) => {
            let chrome_marginal = marginal_pss_per_tab(rows)?;
            #[allow(clippy::cast_precision_loss)]
            let ratio_ok = check_memory_ratio(aux_marginal as f64, chrome_marginal as f64);
            (Some(chrome_marginal), Some(ratio_ok))
        }
        None => (None, None),
    };
    let red = !within_budget || within_ratio == Some(false);
    Ok(MemoryGateVerdict {
        aux_marginal_per_tab: aux_marginal,
        chrome_marginal_per_tab: chrome_marginal,
        within_budget,
        within_ratio,
        red,
    })
}

/// Whether measured Aux PSS meets the 70% budget against the reference
/// browser measured on the same host with the same sampler.
///
/// Both inputs use the same unit. Non-finite or non-positive inputs fail
/// closed.
#[must_use]
pub fn check_memory_ratio(aux: f64, reference: f64) -> bool {
    if !aux.is_finite() || !reference.is_finite() {
        return false;
    }
    if aux < 0.0 || reference <= 0.0 {
        return false;
    }
    aux <= reference * MEMORY_RATIO_BUDGET
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(tabs: usize, pss_bytes: u64) -> MemoryRow {
        MemoryRow {
            tabs,
            pss_bytes,
            samples: vec![pss_bytes],
            steal_ticks: None,
        }
    }

    #[test]
    fn ratio_budget_is_seventy_percent_and_counts_are_pinned() {
        assert!((MEMORY_RATIO_BUDGET - 0.70).abs() < 1.0e-12);
        assert_eq!(MEMORY_TAB_COUNTS, [1, 10, 50]);
    }

    #[test]
    fn ratio_gate_passes_below_budget_and_fails_closed() {
        assert!(check_memory_ratio(70.0, 100.0));
        assert!(!check_memory_ratio(70.1, 100.0));
        assert!(!check_memory_ratio(f64::NAN, 100.0));
        assert!(!check_memory_ratio(70.0, 0.0));
        assert!(!check_memory_ratio(-1.0, 100.0));
    }

    #[test]
    fn fixture_page_is_deterministic_small_and_carries_the_grow_hook() {
        let first = fixture_page_html(4 * 1024 * 1024);
        let second = fixture_page_html(4 * 1024 * 1024);
        assert_eq!(first, second);
        // Today's renderer IPC caps document markup, so the page itself must
        // stay far below that and build its content inside the renderer.
        assert!(first.len() < 48 * 1024);
        assert!(first.starts_with("<!DOCTYPE html>"));
        assert!(first.ends_with("</html>"));
        assert!(first.contains("window.__aePerfLabGrow"));
        assert!(first.contains("window.__aePerfLabTarget = 4194304;"));
    }

    #[test]
    fn stat_ppid_survives_hostile_comm_names() {
        assert_eq!(parse_stat_ppid("123 (a b) c) S 77 123 123"), Some(77));
        assert_eq!(parse_stat_ppid("1 (init) S 0 1 1"), Some(0));
        assert_eq!(parse_stat_ppid("garbage"), None);
    }

    #[test]
    fn footprint_parse_reads_units() {
        let sample = "phys_footprint: 123.5 MB\n";
        assert_eq!(parse_footprint_bytes(sample), Some(129_499_136));
        assert_eq!(parse_footprint_bytes("no such line"), None);
    }

    #[test]
    fn marginal_per_tab_takes_the_worst_consecutive_pair() -> Result<(), MemoryError> {
        let rows = [row(1, 100 << 20), row(10, 190 << 20), row(50, 1090 << 20)];
        // 1->10: 90 MiB / 9 tabs = 10 MiB; 10->50: 900 MiB / 40 = 22.5 MiB.
        let marginal = marginal_pss_per_tab(&rows)?;
        assert_eq!(marginal, (900u64 << 20) / 40);
        assert!(marginal_pss_per_tab(&rows[..1]).is_err());
        assert!(marginal_pss_per_tab(&[row(10, 1), row(10, 2)]).is_err());
        Ok(())
    }

    #[test]
    fn a_tab_count_the_host_cannot_hold_is_refused_before_it_opens() -> Result<(), MemoryError> {
        let gib = 1u64 << 30;
        let rows = [row(1, 400 << 20), row(10, 3400 << 20)];
        // 333 MiB a tab: fifty tabs need about 16.3 GiB, and the host one more.
        assert!(check_host_room(&rows, 50, Some(18 * gib)).is_ok());
        let refused = check_host_room(&rows, 50, Some(16 * gib));
        assert!(
            matches!(&refused, Err(MemoryError::Harness(text)) if text.contains("50 tabs would need")),
            "{refused:?}"
        );
        // One row has no rate yet, and a host that does not say cannot refuse.
        check_host_room(&rows[..1], 10, Some(gib))?;
        check_host_room(&rows, 50, None)?;
        assert!(host_room_bytes().is_some_and(|room| room > gib / 4));
        Ok(())
    }

    #[test]
    fn gate_turns_red_over_budget_or_over_ratio() -> Result<(), MemoryError> {
        let clean = [row(1, 50 << 20), row(10, 140 << 20), row(50, 540 << 20)];
        let verdict = evaluate_memory_gate(&clean, None, 20 << 20)?;
        assert!(verdict.within_budget);
        assert!(!verdict.red);

        // Leaking one ~12 MiB document per tab pushes the marginal over a
        // 20 MiB budget set against a 10 MiB/tab clean baseline.
        let leaked = [row(1, 62 << 20), row(10, 260 << 20), row(50, 1140 << 20)];
        let verdict = evaluate_memory_gate(&leaked, None, 20 << 20)?;
        assert!(!verdict.within_budget);
        assert!(verdict.red);

        let chrome = [row(1, 100 << 20), row(10, 190 << 20), row(50, 990 << 20)];
        let verdict = evaluate_memory_gate(&clean, Some(&chrome), 20 << 20)?;
        assert_eq!(verdict.within_ratio, Some(true));
        assert!(!verdict.red);

        let heavy_aux = [row(1, 100 << 20), row(10, 280 << 20), row(50, 1080 << 20)];
        let verdict = evaluate_memory_gate(&heavy_aux, Some(&chrome), 64 << 20)?;
        assert_eq!(verdict.within_ratio, Some(false));
        assert!(verdict.red);
        Ok(())
    }

    #[test]
    fn settle_band_uses_ratio_above_the_floor() {
        let config = SettleConfig::default();
        assert_eq!(band_bytes(0, &config), config.band_floor_bytes);
        let one_gib = 1u64 << 30;
        assert_eq!(band_bytes(one_gib, &config), (one_gib / 100) * 2);
    }

    #[test]
    fn fixture_server_serves_and_404s() -> Result<(), MemoryError> {
        let server = FixtureServer::start(vec![(
            "/page.html".to_owned(),
            "<!DOCTYPE html><html><body>ok</body></html>".to_owned(),
        )])?;
        let url = server.url("/page.html");
        let addr = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .ok_or_else(|| harness("bad fixture url"))?;
        let (status, body) = webdriver_http(addr, "GET", "/page.html", None)?;
        assert_eq!(status, 200);
        assert!(body.contains("ok"));
        let (status, _) = webdriver_http(addr, "GET", "/missing", None)?;
        assert_eq!(status, 404);
        Ok(())
    }

    /// End-to-end on the shipping browser: two real tabs whose grown
    /// content must be visible in whole-tree PSS (measurement sensitivity).
    /// Linux-only: the lab's PSS source there is `smaps_rollup`; the macOS
    /// path (`footprint`) is exercised by `perf_lab` on a macOS lab host.
    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn two_tab_browser_content_is_visible_in_tree_pss() -> Result<(), MemoryError> {
        let config = AuxBrowserConfig {
            shell_bin: locate_workspace_binary("ae-shell")?,
            renderer_bin: locate_workspace_binary("ae-renderer")?,
        };
        let content_bytes = 1024 * 1024;
        let server = FixtureServer::start(vec![(
            "/memlab/article.html".to_owned(),
            fixture_page_html(content_bytes),
        )])?;
        let url = server.url("/memlab/article.html");
        let settle = SettleConfig {
            interval: Duration::from_millis(100),
            required_stable: 2,
            timeout: Duration::from_secs(90),
            ..SettleConfig::default()
        };
        let two_tabs_content = 2 * 1024 * 1024_u64;
        let mut session = AuxTabsSession::launch(&config, &url, 2)?;
        // The measured tree holds the renderer of every tab.
        assert_eq!(session.renderer_pids.len(), 2);
        let tree = process_tree_pids(session.shell_pid)?;
        for pid in &session.renderer_pids {
            assert_ne!(*pid, session.shell_pid);
            assert!(tree.contains(pid), "renderer {pid} missing from {tree:?}");
        }
        let baseline = settle_tree_pss(session.shell_pid, &settle)?;
        let report = session.grow_content()?;
        let built = report.built_bytes;
        assert!(built >= two_tabs_content);
        // Built content is on the page, not held in a detached element.
        assert!(report.laid_out_px > 768, "{report:?}");
        assert_eq!(report.repainted, 2);
        let grown = settle_tree_pss(session.shell_pid, &settle)?;
        // The renderers hold the content, so a sampler that sees only the
        // root process cannot account for it.
        let root_only = process_pss_bytes(session.shell_pid)?.unwrap_or(0);
        assert!(
            grown.bytes >= root_only.saturating_add(built),
            "tree PSS {} is not {built} bytes above the root process's {root_only}",
            grown.bytes
        );
        session.check_last_painted()?;
        session.leak_one_document_per_tab()?;
        let leaked = settle_tree_pss(session.shell_pid, &settle)?;
        session.shutdown()?;
        // Content built inside the renderers must move whole-tree PSS by at
        // least half its own size; a measurement that cannot see real bytes
        // is the lie this lab replaces. (The leak's visibility at the gate's
        // own 1/10/50 scale is proven by `perf_lab --negative-control`; at
        // two tabs it can hide inside already-committed GC slack.)
        assert!(
            grown.bytes >= baseline.bytes.saturating_add(built / 2),
            "built {built} bytes moved tree PSS only from {} to {}",
            baseline.bytes,
            grown.bytes
        );
        assert!(
            leaked.bytes.saturating_add(16 << 20) >= grown.bytes,
            "tree PSS collapsed after the leak: {} -> {}",
            grown.bytes,
            leaked.bytes
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn a_renderer_that_died_fails_the_measurement() -> Result<(), MemoryError> {
        let config = AuxBrowserConfig {
            shell_bin: locate_workspace_binary("ae-shell")?,
            renderer_bin: locate_workspace_binary("ae-renderer")?,
        };
        let server = FixtureServer::start(vec![(
            "/memlab/article.html".to_owned(),
            fixture_page_html(64 * 1024),
        )])?;
        let session = AuxTabsSession::launch(&config, &server.url("/memlab/article.html"), 1)?;
        session.every_renderer_runs()?;
        let killed = Command::new("kill")
            .args(["-9", &session.renderer_pids[0].to_string()])
            .status()
            .map_err(|error| harness(format!("kill the renderer: {error}")))?;
        assert!(killed.success());
        let deadline = Instant::now() + Duration::from_secs(30);
        while session.every_renderer_runs().is_ok() {
            assert!(Instant::now() < deadline, "the dead renderer still counts");
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// The negative control has to leak something the measure can see. On a
    /// page small enough to be inside the budget, one more document per tab
    /// must raise the marginal figure by half as much again.
    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn a_leaked_document_per_tab_moves_the_per_tab_figure() -> Result<(), MemoryError> {
        let config = AuxBrowserConfig {
            shell_bin: locate_workspace_binary("ae-shell")?,
            renderer_bin: locate_workspace_binary("ae-renderer")?,
        };
        let server = FixtureServer::start(vec![(
            "/memlab/article.html".to_owned(),
            fixture_page_html(32 * 1024),
        )])?;
        let url = server.url("/memlab/article.html");
        let settle = SettleConfig {
            interval: Duration::from_millis(200),
            required_stable: 2,
            timeout: Duration::from_secs(120),
            ..SettleConfig::default()
        };
        let marginal = |leak| {
            let rows = [1, 5]
                .into_iter()
                .map(|tabs| measure_aux_tabs(&config, &url, tabs, &settle, leak))
                .collect::<Result<Vec<_>, _>>()?;
            marginal_pss_per_tab(&rows)
        };
        let clean = marginal(false)?;
        let leaked = marginal(true)?;
        assert!(
            leaked >= clean + clean / 2,
            "a leaked document per tab moved {clean} bytes a tab only to {leaked}"
        );
        Ok(())
    }

    /// Drives the pinned Chrome through the TRUTH-06 `WebDriver` path when
    /// the lab host supplies it (`AUX_CHROME_BIN`, `AUX_CHROMEDRIVER_BIN`).
    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn chrome_two_tab_session_measures_its_tree() -> Result<(), MemoryError> {
        let (Ok(chrome_bin), Ok(chromedriver_bin)) = (
            std::env::var("AUX_CHROME_BIN"),
            std::env::var("AUX_CHROMEDRIVER_BIN"),
        ) else {
            // Without the pinned oracle on this host there is nothing to
            // drive; the perf_lab run supplies it on the lab host.
            return Ok(());
        };
        let config = ChromeConfig {
            chrome_bin: PathBuf::from(chrome_bin),
            chromedriver_bin: PathBuf::from(chromedriver_bin),
            headless: true,
        };
        let server = FixtureServer::start(vec![(
            "/memlab/article.html".to_owned(),
            fixture_page_html(512 * 1024),
        )])?;
        let settle = SettleConfig {
            interval: Duration::from_millis(100),
            required_stable: 2,
            timeout: Duration::from_secs(120),
            ..SettleConfig::default()
        };
        let row = measure_chrome_tabs(&config, &server.url("/memlab/article.html"), 2, &settle)?;
        assert_eq!(row.tabs, 2);
        assert!(row.pss_bytes > 0);
        Ok(())
    }

    #[test]
    fn host_interference_probes_answer_on_linux() {
        if cfg!(target_os = "linux") {
            assert!(host_steal_ticks().is_some());
            assert!(process_run_delay_ns(std::process::id()).is_some());
        } else {
            assert!(host_steal_ticks().is_none());
        }
    }

    #[test]
    fn own_process_tree_pss_is_positive() -> Result<(), MemoryError> {
        // Not every platform exposes PSS; the Linux lab host always does.
        if cfg!(target_os = "linux") {
            let bytes = process_tree_pss_bytes(std::process::id())?;
            assert!(bytes > 0);
        }
        Ok(())
    }
}
