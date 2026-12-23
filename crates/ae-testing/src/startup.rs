//! Real cold-start lab: shipping-browser process launch to the first
//! presented frame, plus the pre-warmed spare-pool assignment check.
//!
//! Spec: Aux Engine SPEC §1 (cold start to first paint under 150 ms,
//! site-isolated renderer launch under 5 ms from a pre-warmed spare pool)
//! and roadmap TRUTH-19 (at least 30 launches, cold and warm page cache,
//! with a negative control).
//!
//! Each launch spawns the shipping multi-process browser
//! (`ae-shell perf-lab --tabs 1`) against a lab-served page and measures the
//! wall clock from just before `spawn` to the browser's flushed
//! `perf-lab first-frame` event, written immediately after the first tab's
//! frame is composited and presented. Cold launches drop the OS page cache
//! first; warm launches rerun immediately. The negative control serves a
//! page whose first paint is delayed by a synchronous script: a measurement
//! that does not grow by that delay is broken, and the budget gate must turn
//! red under it.
//!
//! No launch is ever discarded. The gate passes only when the median of every
//! launch is inside the budget: a disturbed host can only add time. Whether a
//! median over budget is the browser's doing is judged from host probes that
//! run between launches, while no browser is running, because a browser can
//! raise the hypervisor steal and scheduler delay seen during its own launch.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use ae_base::{SiteKey, StoragePartitionId};
use ae_kernel::RendererPool;

use crate::memory::{AuxBrowserConfig, host_steal_ticks, process_run_delay_ns, spawn_line_reader};

/// Cold start to first presented frame budget in nanoseconds (150 ms).
pub const COLD_START_BUDGET_NS: u64 = 150_000_000;

/// Pre-warmed spare assign budget in nanoseconds (5 ms).
pub const SPARE_ASSIGN_BUDGET_NS: u64 = 5_000_000;

/// Fewest launches a gate run accepts, per mode (roadmap TRUTH-19).
pub const STARTUP_MIN_LAUNCHES: usize = 30;

/// Synchronous first-paint delay of the negative-control page, milliseconds.
pub const CONTROL_DELAY_MS: u64 = 400;

/// How long one host probe keeps every CPU busy.
pub const HOST_PROBE_WINDOW: Duration = Duration::from_millis(200);

/// Page cache state of a launch series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageCacheMode {
    /// OS page cache dropped before every launch.
    Cold,
    /// Launch repeated immediately with the cache warm.
    Warm,
}

impl PageCacheMode {
    /// Stable label for documents and receipts.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Warm => "warm",
        }
    }
}

/// Startup lab failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupError {
    /// Spawn, protocol, or parse failure.
    Harness(String),
    /// The page cache could not be dropped on this host.
    ColdCacheUnavailable(String),
    /// The renderer binary or spare pool failed.
    Spare(String),
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(message) => write!(f, "startup lab: {message}"),
            Self::ColdCacheUnavailable(message) => {
                write!(f, "cold page cache unavailable: {message}")
            }
            Self::Spare(message) => write!(f, "spare pool: {message}"),
        }
    }
}

impl std::error::Error for StartupError {}

fn harness(message: impl Into<String>) -> StartupError {
    StartupError::Harness(message.into())
}

/// Where the browser says its first frame went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// An offscreen buffer: the host has no window the browser can present to.
    Headless,
    /// A window on screen.
    Window,
    /// The browser did not say.
    Unreported,
}

impl Surface {
    /// Stable label for documents.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Headless => "headless",
            Self::Window => "window",
            Self::Unreported => "unreported",
        }
    }

    fn of(line: &str) -> Self {
        match field(line, "surface=") {
            Some("headless") => Self::Headless,
            Some("window") => Self::Window,
            _ => Self::Unreported,
        }
    }
}

/// The value after `name` in one protocol line.
fn field<'line>(line: &'line str, name: &str) -> Option<&'line str> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(name))
}

/// One measured launch of the shipping browser.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchSample {
    /// Wall clock from before `spawn` to the first-frame event, external.
    pub wall_ns: u64,
    /// The browser's own first-frame clock from its process entry, when the
    /// event line carried one (cross-check only, never the gated figure).
    pub internal_ns: Option<u64>,
    /// What the frame was presented to.
    pub surface: Surface,
    /// Hypervisor CPU steal ticks across the launch window, when reported.
    /// Recorded only: the browser's own load raises it.
    pub steal_ticks: Option<u64>,
    /// Steal as a fraction of the window's CPU time (ticks at `USER_HZ` 100
    /// over wall time times CPU count), when reported. Recorded only.
    pub steal_fraction: Option<f64>,
    /// The browser process's scheduler run delay at first frame, when
    /// reported. Recorded only.
    pub run_delay_ns: Option<u64>,
}

/// What a launch series says about the startup budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupVerdict {
    /// The median of every launch is inside the budget.
    Pass,
    /// The median is over budget, and stays over it after crediting the
    /// browser with all the CPU the host probes saw withheld.
    Fail,
    /// The series cannot tell: there are too few launches, or the median is
    /// over budget by no more than the host's disturbance could explain.
    Unmeasured,
}

impl StartupVerdict {
    /// Stable label for documents.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unmeasured => "unmeasured",
        }
    }
}

/// A full launch series in one page-cache mode.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupRun {
    /// Cache mode of every launch in this run.
    pub mode: PageCacheMode,
    /// Launches the series asked for.
    pub requested: usize,
    /// One sample per launch, in order.
    pub samples: Vec<LaunchSample>,
    /// [`probe_host_steal`] before the first launch and after every launch,
    /// so launch `i` lies between probes `i` and `i + 1`.
    pub host_probes: Vec<Option<f64>>,
}

impl StartupRun {
    /// Sorted wall-clock samples of every launch in nanoseconds.
    #[must_use]
    pub fn sorted_wall_ns(&self) -> Vec<u64> {
        let mut sorted: Vec<u64> = self.samples.iter().map(|sample| sample.wall_ns).collect();
        sorted.sort_unstable();
        sorted
    }

    /// Wall-clock percentile over every launch in nanoseconds (nearest-rank).
    #[must_use]
    pub fn percentile_wall_ns(&self, percent: u32) -> u64 {
        percentile_ns(&self.sorted_wall_ns(), percent)
    }

    /// Median share of CPU the hypervisor withheld from the probes around
    /// each launch; zero where the host reports no steal.
    #[must_use]
    pub fn host_withheld_fraction(&self) -> f64 {
        let mut around: Vec<f64> = self
            .host_probes
            .windows(2)
            .map(|pair| {
                let reported: Vec<f64> = pair.iter().copied().flatten().collect();
                let count = f64::from(u32::try_from(reported.len().max(1)).unwrap_or(u32::MAX));
                reported.iter().sum::<f64>() / count
            })
            .collect();
        around.sort_unstable_by(f64::total_cmp);
        around.get(around.len() / 2).copied().unwrap_or(0.0)
    }

    /// Judges the series against [`COLD_START_BUDGET_NS`].
    ///
    /// A probe keeps every CPU busy, so it feels at least the steal a launch
    /// does; crediting that whole share back favours the browser, and a
    /// median still over budget is its own.
    #[must_use]
    pub fn verdict(&self) -> StartupVerdict {
        if self.samples.len() < self.requested.max(1) {
            return StartupVerdict::Unmeasured;
        }
        let median = self.percentile_wall_ns(50);
        if median <= COLD_START_BUDGET_NS {
            return StartupVerdict::Pass;
        }
        #[allow(clippy::cast_precision_loss)]
        let own_share = median as f64 * (1.0 - self.host_withheld_fraction().clamp(0.0, 1.0));
        #[allow(clippy::cast_precision_loss)]
        let budget = COLD_START_BUDGET_NS as f64;
        if own_share > budget {
            StartupVerdict::Fail
        } else {
            StartupVerdict::Unmeasured
        }
    }
}

/// Nearest-rank percentile over a sorted slice; zero when empty.
#[must_use]
pub fn percentile_ns(sorted: &[u64], percent: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let percent = u64::from(percent.min(100));
    let len = sorted.len() as u64;
    let rank = (len.saturating_mul(percent)).div_ceil(100).max(1);
    let index = usize::try_from(rank - 1).unwrap_or(0).min(sorted.len() - 1);
    sorted[index]
}

/// Whether a launch series meets the 150 ms budget at its median.
#[must_use]
pub fn check_startup_budget(run: &StartupRun) -> bool {
    run.verdict() == StartupVerdict::Pass
}

/// Builds the lab's plain startup page: small, with visible content.
#[must_use]
pub fn startup_page_html() -> String {
    "<!DOCTYPE html><html><head><title>startup lab</title>\
     <style>h1{color:#123456}p{margin:0}</style></head>\
     <body><h1>aux engine</h1><p>first paint</p></body></html>"
        .to_owned()
}

/// Builds the negative-control page: identical content behind a synchronous
/// script that holds the parser (and so the first paint) for `delay_ms`.
#[must_use]
pub fn control_page_html(delay_ms: u64) -> String {
    format!(
        "<!DOCTYPE html><html><head><title>startup lab control</title>\
         <script>var end = Date.now() + {delay_ms}; while (Date.now() < end) {{}}</script>\
         <style>h1{{color:#123456}}p{{margin:0}}</style></head>\
         <body><h1>aux engine</h1><p>first paint</p></body></html>"
    )
}

/// Drops the OS page cache so the next launch reads binaries and profile
/// state cold.
///
/// Linux writes `3` to `/proc/sys/vm/drop_caches`, directly when running as
/// root and through passwordless `sudo -n` otherwise. macOS runs `purge`.
///
/// # Errors
/// Returns [`StartupError::ColdCacheUnavailable`] when the host denies it.
pub fn drop_page_cache() -> Result<(), StartupError> {
    #[cfg(target_os = "linux")]
    {
        if std::fs::write("/proc/sys/vm/drop_caches", b"3\n").is_ok() {
            return Ok(());
        }
        let status = Command::new("sudo")
            .args(["-n", "sh", "-c", "sync; echo 3 > /proc/sys/vm/drop_caches"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| StartupError::ColdCacheUnavailable(error.to_string()))?;
        if status.success() {
            Ok(())
        } else {
            Err(StartupError::ColdCacheUnavailable(format!(
                "sudo -n drop_caches exited with {status}"
            )))
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let status = Command::new("purge")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| StartupError::ColdCacheUnavailable(error.to_string()))?;
        if status.success() {
            Ok(())
        } else {
            Err(StartupError::ColdCacheUnavailable(format!(
                "purge exited with {status}"
            )))
        }
    }
}

/// Refuses while a process runs one of the browser's binaries: it holds them
/// in memory, so the next launch would not be cold.
fn refuse_a_running_browser(config: &AuxBrowserConfig) -> Result<(), StartupError> {
    match running_instance(&[&config.shell_bin, &config.renderer_bin]) {
        Some(pid) => Err(StartupError::ColdCacheUnavailable(format!(
            "a browser is still running (pid {pid}); a cold start would find it in memory"
        ))),
        None => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn running_instance(binaries: &[&Path]) -> Option<u32> {
    let wanted: Vec<PathBuf> = binaries
        .iter()
        .filter_map(|binary| std::fs::canonicalize(binary).ok())
        .collect();
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .find(|&pid| program_of(pid).is_some_and(|program| wanted.contains(&program)))
}

/// The binary `pid` runs. A sandboxed child hides its `exe` link, but not the
/// path it was started by.
#[cfg(target_os = "linux")]
fn program_of(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .or_else(|| {
            let arguments = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let first = arguments.split(|&byte| byte == 0).next()?;
            std::fs::canonicalize(std::str::from_utf8(first).ok()?).ok()
        })
}

#[cfg(not(target_os = "linux"))]
fn running_instance(binaries: &[&Path]) -> Option<u32> {
    binaries
        .iter()
        .filter_map(|binary| std::fs::canonicalize(binary).ok())
        .find_map(|binary| {
            let found = Command::new("pgrep")
                .arg("-f")
                .arg(format!("^{}", binary.display()))
                .output()
                .ok()?;
            String::from_utf8_lossy(&found.stdout)
                .lines()
                .next()?
                .trim()
                .parse()
                .ok()
        })
}

/// Longest wait for the first-frame event of one launch.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Launches the shipping browser once against `url` and measures the wall
/// clock from before `spawn` to its flushed first-frame event.
///
/// # Errors
/// Returns [`StartupError::Harness`] on spawn, protocol, or exit failure.
pub fn measure_launch(config: &AuxBrowserConfig, url: &str) -> Result<LaunchSample, StartupError> {
    measure_launch_within(config, url, LAUNCH_TIMEOUT)
}

/// [`measure_launch`], waiting `limit` for the whole launch.
fn measure_launch_within(
    config: &AuxBrowserConfig,
    url: &str,
    limit: Duration,
) -> Result<LaunchSample, StartupError> {
    let steal_before = host_steal_ticks();
    let started = Instant::now();
    let mut child = Command::new(&config.shell_bin)
        .arg("perf-lab")
        .arg("--url")
        .arg(url)
        .arg("--tabs")
        .arg("1")
        .arg("--renderer")
        .arg(&config.renderer_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // The browser's own diagnostics go straight to the lab log.
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| harness(format!("spawn {}: {error}", config.shell_bin.display())))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| harness("browser stdout not captured"))?;
    // Read on a thread: a browser that says nothing must not hold the lab.
    let lines = spawn_line_reader(stdout);
    let mut first_frame = None;
    loop {
        let waiting = limit.saturating_sub(started.elapsed());
        match lines.recv_timeout(waiting) {
            Ok(Ok(line)) => {
                if first_frame.is_none() && line.starts_with("perf-lab first-frame") {
                    let sample = sample_at_first_frame(&line, &child, started, steal_before);
                    first_frame = Some(sample);
                }
            }
            Ok(Err(error)) => {
                return Err(abort_launch(&mut child, format!("browser stdout: {error}")));
            }
            // Its output closed: it is on its way out.
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if started.elapsed() >= limit {
            return Err(abort_launch(&mut child, timed_out(first_frame.is_some())));
        }
    }
    let Some(sample) = first_frame else {
        return Err(abort_launch(
            &mut child,
            "browser exited before its first frame".to_owned(),
        ));
    };
    loop {
        let exited = child
            .try_wait()
            .map_err(|error| harness(format!("wait for browser: {error}")))?;
        match exited {
            Some(status) if status.success() => return Ok(sample),
            Some(status) => return Err(harness(format!("browser exited with {status}"))),
            None if started.elapsed() >= limit => {
                return Err(abort_launch(&mut child, timed_out(true)));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

fn timed_out(after_first_frame: bool) -> String {
    let what = if after_first_frame {
        "browser exit"
    } else {
        "the first frame"
    };
    format!("timed out waiting for {what}")
}

/// Reads the clocks as the first frame's line arrives.
fn sample_at_first_frame(
    line: &str,
    child: &Child,
    started: Instant,
    steal_before: Option<u64>,
) -> LaunchSample {
    let wall_ns = elapsed_ns(started);
    let run_delay_ns = process_run_delay_ns(child.id());
    let steal_ticks = match (steal_before, host_steal_ticks()) {
        (Some(before), Some(after)) => Some(after.saturating_sub(before)),
        _ => None,
    };
    LaunchSample {
        wall_ns,
        internal_ns: field(line, "elapsed_ns=").and_then(|value| value.parse().ok()),
        surface: Surface::of(line),
        steal_ticks,
        steal_fraction: steal_ticks.map(|ticks| steal_cpu_fraction(ticks, wall_ns)),
        run_delay_ns,
    }
}

/// Steal ticks (`USER_HZ` 100) over the window's CPU time (wall times CPUs).
fn steal_cpu_fraction(steal_ticks: u64, wall_ns: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let cpu_time_ns = wall_ns.max(1) as f64 * cpu_count() as f64;
    #[allow(clippy::cast_precision_loss)]
    let stolen_ns = steal_ticks as f64 * 10_000_000.0;
    stolen_ns / cpu_time_ns
}

fn cpu_count() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// Keeps every CPU busy for [`HOST_PROBE_WINDOW`] and returns the share of
/// that time the hypervisor withheld (`None` where it reports no steal).
///
/// Call it only while no browser is running: the reading then depends on the
/// host and its other tenants, never on what is being measured.
#[must_use]
pub fn probe_host_steal() -> Option<f64> {
    let before = host_steal_ticks()?;
    let started = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..cpu_count() {
            scope.spawn(|| {
                while started.elapsed() < HOST_PROBE_WINDOW {
                    std::hint::spin_loop();
                }
            });
        }
    });
    let window_ns = elapsed_ns(started);
    let stolen = host_steal_ticks()?.saturating_sub(before);
    Some(steal_cpu_fraction(stolen, window_ns).min(1.0))
}

fn abort_launch(child: &mut Child, message: String) -> StartupError {
    let _ = child.kill();
    let _ = child.wait();
    harness(message)
}

/// Runs `launches` measured launches of the shipping browser against `url`
/// in the given page-cache mode, probing the host between them.
///
/// # Errors
/// Returns [`StartupError`] when a launch fails, or cold cache dropping is
/// unavailable in [`PageCacheMode::Cold`].
pub fn run_startup_series(
    config: &AuxBrowserConfig,
    url: &str,
    launches: usize,
    mode: PageCacheMode,
) -> Result<StartupRun, StartupError> {
    if launches == 0 {
        return Err(harness("a startup series needs at least one launch"));
    }
    let mut samples = Vec::with_capacity(launches);
    let mut host_probes = vec![probe_host_steal()];
    while samples.len() < launches {
        if mode == PageCacheMode::Cold {
            refuse_a_running_browser(config)?;
            drop_page_cache()?;
        }
        samples.push(measure_launch(config, url)?);
        host_probes.push(probe_host_steal());
    }
    Ok(StartupRun {
        mode,
        requested: launches,
        samples,
        host_probes,
    })
}

// ---------------------------------------------------------------------------
// Pre-warmed spare pool (real renderer process, IPC-timed assignment)
// ---------------------------------------------------------------------------

/// One spare-pool measurement, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpareAssignSample {
    /// Pre-warmed `acquire_for_site` (spawn excluded, IPC included).
    pub assign_ns: u64,
    /// Full `warm_spare` spawn cost, reported separately, never gated.
    pub spawn_ns: u64,
}

/// Whether a spare assign meets the 5 ms budget (spawn excluded).
#[must_use]
pub const fn check_spare_assign(sample: &SpareAssignSample) -> bool {
    sample.assign_ns <= SPARE_ASSIGN_BUDGET_NS
}

/// Locates the built `ae-renderer` binary above the current executable.
///
/// # Errors
/// Returns [`StartupError::Spare`] when no binary is found.
pub fn locate_renderer_binary() -> Result<PathBuf, StartupError> {
    let current = std::env::current_exe()
        .map_err(|error| StartupError::Spare(format!("current executable: {error}")))?;
    let Some(dir) = current.parent() else {
        return Err(StartupError::Spare(
            "current executable has no parent directory".to_owned(),
        ));
    };
    let direct = dir.join("ae-renderer");
    if direct.is_file() {
        return Ok(direct);
    }
    for ancestor in dir.ancestors().skip(1) {
        let candidate = ancestor.join("ae-renderer");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(StartupError::Spare(
        "ae-renderer binary not found; run `cargo build --workspace` first".to_owned(),
    ))
}

/// Measures one pre-warmed spare assign cycle.
///
/// `warm_spare` spawns the idle renderer (timed separately as `spawn_ns`),
/// then only the `acquire_for_site` IPC is timed as `assign_ns`. The acquired
/// renderer is shut down before returning.
///
/// # Errors
/// Returns [`StartupError::Spare`] when spawn, assign, ping, or shutdown fails.
pub fn sample_spare_assign(renderer_binary: &Path) -> Result<SpareAssignSample, StartupError> {
    let mut pool = RendererPool::new(renderer_binary.to_path_buf());
    let started = Instant::now();
    pool.warm_spare()
        .map_err(|error| StartupError::Spare(error.to_string()))?;
    let spawn_ns = elapsed_ns(started);

    let site = SiteKey::new("https", "example.com")
        .map_err(|error| StartupError::Spare(error.to_string()))?;
    let partition = StoragePartitionId::new(1);
    let started = Instant::now();
    let renderer = pool
        .acquire_for_site(partition, site)
        .map_err(|error| StartupError::Spare(error.to_string()))?;
    let assign_ns = elapsed_ns(started);
    let mut renderer = renderer;
    renderer
        .ping(0xA0E0_1AB0)
        .map_err(|error| StartupError::Spare(error.to_string()))?;
    renderer
        .shutdown()
        .map_err(|error| StartupError::Spare(error.to_string()))?;
    Ok(SpareAssignSample {
        assign_ns,
        spawn_ns,
    })
}

fn elapsed_ns(started: Instant) -> u64 {
    let nanos = started.elapsed().as_nanos();
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit_sample(wall_ns: u64) -> LaunchSample {
        LaunchSample {
            wall_ns,
            internal_ns: None,
            surface: Surface::Headless,
            steal_ticks: Some(0),
            steal_fraction: Some(0.0),
            run_delay_ns: Some(0),
        }
    }

    fn series(walls: &[u64], probe: Option<f64>) -> StartupRun {
        StartupRun {
            mode: PageCacheMode::Warm,
            requested: walls.len(),
            samples: walls.iter().map(|wall| fit_sample(*wall)).collect(),
            host_probes: vec![probe; walls.len() + 1],
        }
    }

    /// A browser that makes itself slow also raises its own scheduler run
    /// delay and the steal seen during its launch. Those launches count.
    #[test]
    fn a_launch_the_browser_slowed_itself_counts() {
        let slowed = LaunchSample {
            steal_fraction: Some(0.4),
            run_delay_ns: Some(400_000_000),
            ..fit_sample(600_000_000)
        };
        let mut run = series(&[50_000_000; 10], Some(0.0));
        run.samples[..6].fill(slowed);
        assert_eq!(run.verdict(), StartupVerdict::Fail);
        assert!(!check_startup_budget(&run));
    }

    #[test]
    fn only_the_host_probes_can_excuse_a_median_over_budget() {
        let slow = [600_000_000; 3];
        let near = [240_000_000; 3];
        assert_eq!(series(&slow, Some(0.5)).verdict(), StartupVerdict::Fail);
        assert_eq!(series(&slow, None).verdict(), StartupVerdict::Fail);
        assert_eq!(series(&near, Some(0.0)).verdict(), StartupVerdict::Fail);
        assert_eq!(
            series(&near, Some(0.5)).verdict(),
            StartupVerdict::Unmeasured
        );
        assert_eq!(
            series(&slow, Some(1.0)).verdict(),
            StartupVerdict::Unmeasured
        );
        // A disturbed host only adds time, so a median inside budget stands.
        assert_eq!(
            series(&[100_000_000; 3], Some(0.9)).verdict(),
            StartupVerdict::Pass
        );
        // One probe can report nothing while its neighbour reports steal.
        let mut half = series(&near, Some(0.5));
        half.host_probes = vec![None, Some(0.5), None, Some(0.5)];
        assert!((half.host_withheld_fraction() - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn a_host_probe_reads_a_share_of_cpu_time() {
        if let Some(share) = probe_host_steal() {
            assert!((0.0..=1.0).contains(&share), "{share}");
        }
        // 40 steal ticks (400 ms) over a 140 ms window is more than a third
        // of up to eight CPUs.
        let share = steal_cpu_fraction(40, 140_000_000);
        assert!(share * f64::from(u32::try_from(cpu_count()).unwrap_or(u32::MAX)) > 2.8);
    }

    #[test]
    fn budgets_and_launch_floor_match_the_roadmap() {
        assert_eq!(COLD_START_BUDGET_NS, 150_000_000);
        assert_eq!(SPARE_ASSIGN_BUDGET_NS, 5_000_000);
        assert_eq!(STARTUP_MIN_LAUNCHES, 30);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let sorted: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile_ns(&sorted, 50), 50);
        assert_eq!(percentile_ns(&sorted, 95), 95);
        assert_eq!(percentile_ns(&sorted, 100), 100);
        assert_eq!(percentile_ns(&[42], 50), 42);
        assert_eq!(percentile_ns(&[], 50), 0);
    }

    #[test]
    fn budget_gate_uses_the_median_and_fails_short_runs() {
        let fast = series(&[90_000_000, 100_000_000, 900_000_000], Some(0.0));
        assert!(check_startup_budget(&fast));
        assert!(!check_startup_budget(&series(
            &[COLD_START_BUDGET_NS + 1],
            Some(0.0)
        )));
        let empty = series(&[], Some(0.0));
        assert_eq!(empty.verdict(), StartupVerdict::Unmeasured);
        let mut short = series(&[1_000_000], Some(0.0));
        short.requested = 2;
        assert_eq!(short.verdict(), StartupVerdict::Unmeasured);
    }

    #[test]
    fn control_page_embeds_the_delay_and_modes_label() {
        let page = control_page_html(CONTROL_DELAY_MS);
        assert!(page.contains("Date.now() + 400"));
        assert!(startup_page_html().contains("first paint"));
        assert_eq!(PageCacheMode::Cold.label(), "cold");
        assert_eq!(PageCacheMode::Warm.label(), "warm");
    }

    /// End-to-end on the shipping browser: real launches present a first
    /// frame, and the delayed control page must slow the measured startup by
    /// most of its injected delay (measurement sensitivity).
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn real_launches_measure_to_first_frame_and_see_the_control_delay() -> Result<(), StartupError>
    {
        let config = AuxBrowserConfig {
            shell_bin: crate::memory::locate_workspace_binary("ae-shell")
                .map_err(|error| StartupError::Harness(error.to_string()))?,
            renderer_bin: crate::memory::locate_workspace_binary("ae-renderer")
                .map_err(|error| StartupError::Harness(error.to_string()))?,
        };
        let server = crate::memory::FixtureServer::start(vec![
            ("/startlab/page.html".to_owned(), startup_page_html()),
            (
                "/startlab/control.html".to_owned(),
                control_page_html(CONTROL_DELAY_MS),
            ),
        ])
        .map_err(|error| StartupError::Harness(error.to_string()))?;
        let plain = run_startup_series(
            &config,
            &server.url("/startlab/page.html"),
            2,
            PageCacheMode::Warm,
        )?;
        for sample in &plain.samples {
            assert!(sample.wall_ns > 0);
            if let Some(internal) = sample.internal_ns {
                assert!(internal <= sample.wall_ns);
            }
        }
        let control = run_startup_series(
            &config,
            &server.url("/startlab/control.html"),
            2,
            PageCacheMode::Warm,
        )?;
        // The injected delay dwarfs host noise, on a disturbed host too.
        let injected_ns = CONTROL_DELAY_MS * 1_000_000;
        assert!(
            control.percentile_wall_ns(50)
                >= plain.percentile_wall_ns(50).saturating_add(injected_ns / 2),
            "control p50 {} did not grow over plain p50 {}",
            control.percentile_wall_ns(50),
            plain.percentile_wall_ns(50)
        );
        Ok(())
    }

    /// A temporary directory holding a fake browser binary.
    #[cfg(target_os = "linux")]
    fn fake_browser(name: &str, script: Option<&str>) -> Result<PathBuf, StartupError> {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("aux-fake-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|error| harness(error.to_string()))?;
        let path = dir.join(name);
        match script {
            Some(script) => std::fs::write(&path, script),
            None => std::fs::copy("/bin/sleep", &path).map(drop),
        }
        .and_then(|()| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)))
        .map_err(|error| harness(error.to_string()))?;
        Ok(path)
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn a_browser_that_says_nothing_ends_the_launch() -> Result<(), StartupError> {
        let shell_bin = fake_browser("silent", Some("#!/bin/sh\nexec sleep 600\n"))?;
        let config = AuxBrowserConfig {
            renderer_bin: shell_bin.clone(),
            shell_bin,
        };
        let started = Instant::now();
        let result = measure_launch_within(&config, "http://127.0.0.1:9/", Duration::from_secs(2));
        assert!(
            matches!(&result, Err(StartupError::Harness(text)) if text.contains("timed out")),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(30));
        Ok(())
    }

    /// A browser left running keeps its binary mapped, so a "cold" launch
    /// would find it in memory.
    #[cfg(target_os = "linux")]
    #[test]
    #[cfg_attr(miri, ignore = "starts processes, which Miri cannot do")]
    fn a_cold_series_refuses_while_a_browser_runs() -> Result<(), StartupError> {
        let shell_bin = fake_browser("idle", None)?;
        let mut idle = Command::new(&shell_bin)
            .arg("600")
            .spawn()
            .map_err(|error| harness(error.to_string()))?;
        let config = AuxBrowserConfig {
            renderer_bin: PathBuf::from("/nonexistent/ae-renderer"),
            shell_bin,
        };
        let result = run_startup_series(&config, "http://127.0.0.1:9/", 1, PageCacheMode::Cold);
        let _ = idle.kill();
        let _ = idle.wait();
        assert!(
            matches!(&result, Err(StartupError::ColdCacheUnavailable(text))
                if text.contains("still running")),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn empty_series_is_rejected() {
        let config = AuxBrowserConfig {
            shell_bin: PathBuf::from("/nonexistent/ae-shell"),
            renderer_bin: PathBuf::from("/nonexistent/ae-renderer"),
        };
        assert!(
            run_startup_series(&config, "http://127.0.0.1:9/", 0, PageCacheMode::Warm).is_err()
        );
    }
}
