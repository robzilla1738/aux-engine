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

use std::fmt;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ae_base::{SiteKey, StoragePartitionId};
use ae_kernel::RendererPool;

use crate::memory::{AuxBrowserConfig, host_steal_ticks, process_run_delay_ns};

/// Cold start to first presented frame budget in nanoseconds (150 ms).
pub const COLD_START_BUDGET_NS: u64 = 150_000_000;

/// Pre-warmed spare assign budget in nanoseconds (5 ms).
pub const SPARE_ASSIGN_BUDGET_NS: u64 = 5_000_000;

/// Fewest launches a gate run accepts, per mode (roadmap TRUTH-19).
pub const STARTUP_MIN_LAUNCHES: usize = 30;

/// Synchronous first-paint delay of the negative-control page, milliseconds.
pub const CONTROL_DELAY_MS: u64 = 400;

/// Scheduler run delay above which a launch is unfit, nanoseconds.
///
/// Cloud hypervisors steal 0% to over 30% of CPU; a launch the host
/// disturbed is repeated and its time never backs a verdict.
pub const UNFIT_RUN_DELAY_NS: u64 = 20_000_000;

/// Hypervisor steal above this fraction of the launch window's CPU time
/// marks the launch unfit.
pub const UNFIT_STEAL_CPU_FRACTION: f64 = 0.02;

/// Hard cap on repeats while collecting undisturbed launches, as a multiple
/// of the requested series length.
pub const MAX_LAUNCH_ATTEMPT_FACTOR: usize = 5;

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

/// One measured launch of the shipping browser.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchSample {
    /// Wall clock from before `spawn` to the first-frame event, external.
    pub wall_ns: u64,
    /// The browser's own first-frame clock from its process entry, when the
    /// event line carried one (cross-check only, never the gated figure).
    pub internal_ns: Option<u64>,
    /// Hypervisor CPU steal ticks across the launch window, when reported.
    pub steal_ticks: Option<u64>,
    /// Steal as a fraction of the window's CPU time (ticks at `USER_HZ` 100
    /// over wall time times CPU count), when reported.
    pub steal_fraction: Option<f64>,
    /// The browser process's scheduler run delay at first frame, when
    /// reported.
    pub run_delay_ns: Option<u64>,
}

impl LaunchSample {
    /// Whether the host left this launch undisturbed: hypervisor steal
    /// inside [`UNFIT_STEAL_CPU_FRACTION`] and scheduler run delay inside
    /// [`UNFIT_RUN_DELAY_NS`]. A disturbed launch's time never backs a
    /// verdict. Hosts that report neither counter (macOS) count as fit; the
    /// lab host's discipline is recorded separately.
    #[must_use]
    pub fn is_fit(&self) -> bool {
        self.steal_fraction.unwrap_or(0.0) <= UNFIT_STEAL_CPU_FRACTION
            && self.run_delay_ns.unwrap_or(0) <= UNFIT_RUN_DELAY_NS
    }
}

/// A full launch series in one page-cache mode. `samples` records every
/// attempt with its interference counters; only undisturbed samples back
/// percentiles and verdicts.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupRun {
    /// Cache mode of every launch in this run.
    pub mode: PageCacheMode,
    /// Undisturbed launches the series asked for.
    pub requested: usize,
    /// One sample per attempted launch, in order, fitness recorded.
    pub samples: Vec<LaunchSample>,
}

impl StartupRun {
    /// The undisturbed samples, in launch order.
    #[must_use]
    pub fn fit_samples(&self) -> Vec<&LaunchSample> {
        self.samples.iter().filter(|s| s.is_fit()).collect()
    }

    /// Launches the host disturbed (their times back no verdict).
    #[must_use]
    pub fn unfit_discarded(&self) -> usize {
        self.samples.len() - self.fit_samples().len()
    }

    /// Whether the host produced the requested undisturbed launches.
    #[must_use]
    pub fn host_fit(&self) -> bool {
        self.fit_samples().len() >= self.requested
    }

    /// Sorted undisturbed wall-clock samples in nanoseconds.
    #[must_use]
    pub fn sorted_wall_ns(&self) -> Vec<u64> {
        let mut sorted: Vec<u64> = self
            .fit_samples()
            .iter()
            .map(|sample| sample.wall_ns)
            .collect();
        sorted.sort_unstable();
        sorted
    }

    /// Undisturbed wall-clock percentile in nanoseconds (nearest-rank).
    #[must_use]
    pub fn percentile_wall_ns(&self, percent: u32) -> u64 {
        percentile_ns(&self.sorted_wall_ns(), percent)
    }

    /// Percentile over every attempt, disturbed included: sensitivity
    /// checks only (the negative control's injected delay dwarfs host
    /// noise), never a budget verdict.
    #[must_use]
    pub fn percentile_wall_ns_raw(&self, percent: u32) -> u64 {
        let mut sorted: Vec<u64> = self.samples.iter().map(|sample| sample.wall_ns).collect();
        sorted.sort_unstable();
        percentile_ns(&sorted, percent)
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

/// Whether a launch series meets the 150 ms budget at its undisturbed
/// median. A series the host disturbed out of its requested sample count
/// fails closed (the gate reports it unmeasured, never a pass).
#[must_use]
pub fn check_startup_budget(run: &StartupRun) -> bool {
    run.host_fit()
        && !run.fit_samples().is_empty()
        && run.percentile_wall_ns(50) <= COLD_START_BUDGET_NS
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

/// Longest wait for the first-frame event of one launch.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Launches the shipping browser once against `url` and measures the wall
/// clock from before `spawn` to its flushed first-frame event.
///
/// # Errors
/// Returns [`StartupError::Harness`] on spawn, protocol, or exit failure.
pub fn measure_launch(config: &AuxBrowserConfig, url: &str) -> Result<LaunchSample, StartupError> {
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
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let wall_ns;
    let internal_ns;
    let steal_ticks;
    let steal_fraction;
    let run_delay_ns;
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| abort_launch(&mut child, format!("browser stdout: {error}")))?;
        if read == 0 {
            return Err(abort_launch(
                &mut child,
                "browser exited before its first frame".to_owned(),
            ));
        }
        if line.starts_with("perf-lab first-frame") {
            wall_ns = elapsed_ns(started);
            run_delay_ns = process_run_delay_ns(child.id());
            steal_ticks = match (steal_before, host_steal_ticks()) {
                (Some(before), Some(after)) => Some(after.saturating_sub(before)),
                _ => None,
            };
            steal_fraction = steal_ticks.map(|ticks| steal_cpu_fraction(ticks, wall_ns));
            internal_ns = line
                .rsplit_once("elapsed_ns=")
                .and_then(|(_, value)| value.trim().parse::<u64>().ok());
            break;
        }
        if started.elapsed() > LAUNCH_TIMEOUT {
            return Err(abort_launch(
                &mut child,
                "timed out waiting for the first frame".to_owned(),
            ));
        }
    }
    // Drain the remaining lines so the browser never blocks on a full pipe,
    // then reap its clean exit.
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                return Err(abort_launch(&mut child, format!("browser stdout: {error}")));
            }
        }
        if started.elapsed() > LAUNCH_TIMEOUT {
            return Err(abort_launch(
                &mut child,
                "timed out waiting for browser exit".to_owned(),
            ));
        }
    }
    let status = child
        .wait()
        .map_err(|error| harness(format!("wait for browser: {error}")))?;
    if !status.success() {
        return Err(harness(format!("browser exited with {status}")));
    }
    Ok(LaunchSample {
        wall_ns,
        internal_ns,
        steal_ticks,
        steal_fraction,
        run_delay_ns,
    })
}

/// Steal ticks (`USER_HZ` 100) over the window's CPU time (wall times CPUs).
fn steal_cpu_fraction(steal_ticks: u64, wall_ns: u64) -> f64 {
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    #[allow(clippy::cast_precision_loss)]
    let cpu_time_ns = wall_ns.max(1) as f64 * cpus as f64;
    #[allow(clippy::cast_precision_loss)]
    let stolen_ns = steal_ticks as f64 * 10_000_000.0;
    stolen_ns / cpu_time_ns
}

fn abort_launch(child: &mut std::process::Child, message: String) -> StartupError {
    let _ = child.kill();
    let _ = child.wait();
    harness(message)
}

/// Runs `launches` measured launches of the shipping browser against `url`
/// in the given page-cache mode.
///
/// # Errors
/// Returns [`StartupError`] when a launch fails, or cold cache dropping is
/// unavailable in [`PageCacheMode::Cold`].
/// Launches until `launches` undisturbed samples exist, repeating disturbed
/// ones, capped at [`MAX_LAUNCH_ATTEMPT_FACTOR`] times the series length.
/// Every attempt is recorded with its interference counters; when the cap is
/// hit first, the run comes back with `host_fit() == false` and the gate
/// reports the host unfit instead of gating on disturbed times.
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
    let attempt_cap = launches.saturating_mul(MAX_LAUNCH_ATTEMPT_FACTOR);
    let mut fit = 0usize;
    while fit < launches && samples.len() < attempt_cap {
        if mode == PageCacheMode::Cold {
            drop_page_cache()?;
        }
        let sample = measure_launch(config, url)?;
        fit += usize::from(sample.is_fit());
        samples.push(sample);
    }
    Ok(StartupRun {
        mode,
        requested: launches,
        samples,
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
            steal_ticks: Some(0),
            steal_fraction: Some(0.0),
            run_delay_ns: Some(0),
        }
    }

    #[test]
    fn fitness_rejects_heavy_steal_and_heavy_run_delay() {
        assert!(fit_sample(1).is_fit());
        let stolen = LaunchSample {
            steal_fraction: Some(UNFIT_STEAL_CPU_FRACTION * 2.0),
            ..fit_sample(1)
        };
        assert!(!stolen.is_fit());
        let delayed = LaunchSample {
            run_delay_ns: Some(UNFIT_RUN_DELAY_NS + 1),
            ..fit_sample(1)
        };
        assert!(!delayed.is_fit());
        let unreported = LaunchSample {
            wall_ns: 1,
            internal_ns: None,
            steal_ticks: None,
            steal_fraction: None,
            run_delay_ns: None,
        };
        assert!(unreported.is_fit());
        // 40 steal ticks over a 140 ms launch on 8 CPUs is ~36% stolen.
        let fraction = steal_cpu_fraction(40, 140_000_000);
        assert!(fraction > UNFIT_STEAL_CPU_FRACTION);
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
    fn budget_gate_uses_the_median_and_fails_empty_runs() {
        let fast = StartupRun {
            mode: PageCacheMode::Warm,
            requested: 3,
            samples: vec![
                fit_sample(90_000_000),
                fit_sample(100_000_000),
                fit_sample(900_000_000),
            ],
        };
        assert!(check_startup_budget(&fast));
        let slow = StartupRun {
            mode: PageCacheMode::Cold,
            requested: 1,
            samples: vec![fit_sample(COLD_START_BUDGET_NS + 1)],
        };
        assert!(!check_startup_budget(&slow));
        let empty = StartupRun {
            mode: PageCacheMode::Cold,
            requested: 1,
            samples: Vec::new(),
        };
        assert!(!check_startup_budget(&empty));
        // A host that disturbed the series out of its requested count never
        // passes, whatever the disturbed times say.
        let unfit_host = StartupRun {
            mode: PageCacheMode::Warm,
            requested: 2,
            samples: vec![
                fit_sample(1_000_000),
                LaunchSample {
                    steal_fraction: Some(0.5),
                    ..fit_sample(1_000_000)
                },
            ],
        };
        assert!(!unfit_host.host_fit());
        assert!(!check_startup_budget(&unfit_host));
        assert_eq!(unfit_host.unfit_discarded(), 1);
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
        // Sensitivity holds on raw attempts too: the injected delay dwarfs
        // host noise, and a stolen-CPU host may never produce fit launches.
        let injected_ns = CONTROL_DELAY_MS * 1_000_000;
        assert!(
            control.percentile_wall_ns_raw(50)
                >= plain
                    .percentile_wall_ns_raw(50)
                    .saturating_add(injected_ns / 2),
            "control raw p50 {} did not grow over plain raw p50 {}",
            control.percentile_wall_ns_raw(50),
            plain.percentile_wall_ns_raw(50)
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
