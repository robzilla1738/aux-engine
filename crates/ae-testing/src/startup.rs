//! Cold-start and spare-pool launch budget checks for the pinned perf lab.
//!
//! Spec: Aux Engine SPEC §1 (cold start to first paint under 150 ms,
//! site-isolated renderer launch under 5 ms from a pre-warmed spare pool)
//! and §23 (pre-warmed spare renderer pool, `CoW` shared mappings).
//!
//! The cold-start proxy measures an in-process boot (event loop, DOM host,
//! first evaluation) plus an offline first paint (`render_html`) on a tiny
//! document. The full shell-binary wall time is captured by
//! `tools/perf/lab.sh` around the `render` CLI. The spare-pool proxy times
//! `RendererPool::acquire_for_site` on a pre-warmed pool, so process spawn is
//! excluded by construction; the spawn cost is reported separately and is not
//! subject to the 5 ms budget.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ae_base::{SiteKey, StoragePartitionId};
use ae_kernel::RendererPool;

/// Cold start to first paint budget in nanoseconds (150 ms).
pub const COLD_START_BUDGET_NS: u64 = 150_000_000;

/// Pre-warmed spare assign budget in nanoseconds (5 ms).
pub const SPARE_ASSIGN_BUDGET_NS: u64 = 5_000_000;

/// Tiny first-paint document: one styled heading and one paragraph.
const FIRST_PAINT_DOCUMENT: &str = concat!(
    "<!DOCTYPE html><html><head><title>lab</title>",
    "<style>h1{color:#123456}p{margin:0}</style></head>",
    "<body><h1>aux engine</h1><p>first paint</p></body></html>"
);

/// One cold-start measurement, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColdStartSample {
    /// Event-loop creation with the default GC configuration.
    pub boot_ns: u64,
    /// DOM host install plus first trivial evaluation.
    pub first_eval_ns: u64,
    /// Offline first paint of the tiny document.
    pub first_paint_ns: u64,
    /// Sum of the three stages.
    pub total_ns: u64,
}

/// One spare-pool measurement, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpareAssignSample {
    /// Pre-warmed `acquire_for_site` (spawn excluded, IPC included).
    pub assign_ns: u64,
    /// Full `warm_spare` spawn cost, reported separately, never gated.
    pub spawn_ns: u64,
}

/// Startup bench failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupError {
    /// The event loop, DOM host, or evaluation failed.
    Harness(String),
    /// Offline first paint failed.
    Render(String),
    /// The renderer binary or spare pool failed.
    Spare(String),
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(message) => write!(f, "startup harness: {message}"),
            Self::Render(message) => write!(f, "first paint failed: {message}"),
            Self::Spare(message) => write!(f, "spare pool: {message}"),
        }
    }
}

impl std::error::Error for StartupError {}

/// Measures one cold-start proxy sample.
///
/// # Errors
/// Returns [`StartupError`] when the event loop, DOM host, evaluation, or
/// first paint fails.
pub fn sample_cold_start() -> Result<ColdStartSample, StartupError> {
    let started = Instant::now();
    let mut shell = ae_runtime::EventLoop::with_config(ae_gc::GcConfig::default())
        .map_err(|error| StartupError::Harness(error.to_string()))?;
    let boot_ns = elapsed_ns(started);

    let started = Instant::now();
    shell
        .window()
        .install_dom()
        .map_err(|error| StartupError::Harness(error.to_string()))?;
    let outcome = shell
        .window()
        .eval("1 + 2")
        .map_err(|error| StartupError::Harness(error.to_string()))?;
    if outcome.value.trim() != "3" {
        return Err(StartupError::Harness(format!(
            "first evaluation returned '{}', expected '3'",
            outcome.value
        )));
    }
    let first_eval_ns = elapsed_ns(started);

    let started = Instant::now();
    let page = ae_shell_headless::render::render_html(
        FIRST_PAINT_DOCUMENT,
        &ae_shell_headless::render::RenderOptions::default(),
    )
    .map_err(|error| StartupError::Render(error.to_string()))?;
    if page.png.is_empty() || page.width == 0 || page.height == 0 {
        return Err(StartupError::Render(
            "first paint produced an empty canvas".to_owned(),
        ));
    }
    let first_paint_ns = elapsed_ns(started);

    let total_ns = boot_ns
        .checked_add(first_eval_ns)
        .and_then(|total| total.checked_add(first_paint_ns))
        .ok_or_else(|| StartupError::Harness("cold-start total overflow".to_owned()))?;
    Ok(ColdStartSample {
        boot_ns,
        first_eval_ns,
        first_paint_ns,
        total_ns,
    })
}

/// Whether a cold-start sample meets the 150 ms budget.
#[must_use]
pub const fn check_cold_start(sample: &ColdStartSample) -> bool {
    sample.total_ns <= COLD_START_BUDGET_NS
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

    #[test]
    fn budgets_match_spec_section_1() {
        assert_eq!(COLD_START_BUDGET_NS, 150_000_000);
        assert_eq!(SPARE_ASSIGN_BUDGET_NS, 5_000_000);
    }

    #[test]
    fn gates_pass_fast_samples_and_block_slow_ones() {
        let fast = ColdStartSample {
            boot_ns: 1_000_000,
            first_eval_ns: 500_000,
            first_paint_ns: 8_000_000,
            total_ns: 9_500_000,
        };
        assert!(check_cold_start(&fast));
        let slow = ColdStartSample {
            boot_ns: 1_000_000,
            first_eval_ns: 500_000,
            first_paint_ns: 200_000_000,
            total_ns: 201_500_000,
        };
        assert!(!check_cold_start(&slow));
        assert!(check_spare_assign(&SpareAssignSample {
            assign_ns: 1_000_000,
            spawn_ns: 400_000_000,
        }));
        assert!(!check_spare_assign(&SpareAssignSample {
            assign_ns: 6_000_000,
            spawn_ns: 400_000_000,
        }));
    }

    // Requires `ae_gc::cage` (`mmap` with `PROT_NONE`), which Miri does not support.
    #[cfg(not(miri))]
    #[test]
    fn cold_start_sample_completes_with_a_real_first_paint() -> Result<(), StartupError> {
        let sample = sample_cold_start()?;
        assert!(sample.boot_ns > 0);
        assert!(sample.first_eval_ns > 0);
        assert!(sample.first_paint_ns > 0);
        assert_eq!(
            sample.total_ns,
            sample
                .boot_ns
                .saturating_add(sample.first_eval_ns)
                .saturating_add(sample.first_paint_ns)
        );
        Ok(())
    }
}
