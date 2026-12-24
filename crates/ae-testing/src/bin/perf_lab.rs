#![forbid(unsafe_code)]

//! Pinned-lab runner: drives the shipping multi-process browser (and the
//! pinned Chrome through the TRUTH-06 `WebDriver` path) for the perf-lab
//! gates, writing one evidence document plus a v2 receipt.
//!
//! Spec: Aux Engine SPEC §1 and §23; roadmap §9.1 (hosts, settle, PSS over
//! the process tree) and §9.3 (negative controls, claim rules). See
//! `docs/perf-lab.md`.
//!
//! Usage:
//! `perf_lab --out <json> [--enforce] [--iterations N] [--warmup N]`
//! `         [--shell-bin <ae-shell>] [--renderer-bin <ae-renderer>]`
//! `         [--chrome-bin <chrome>] [--chromedriver-bin <chromedriver>]`
//! `         [--chrome-headless] [--skip-browser-labs] [--negative-control]`
//! `         [--launches N]`
//!
//! The memory lab launches `ae-shell perf-lab` with 1, 10 and 50 real tabs,
//! settles by event, and sums PSS over the whole process tree. When the
//! Chrome binaries are supplied, the pinned Chrome is measured the same way.
//! On a virtualized host every result is a smoke test: the tool refuses to
//! record or print any claim against Chrome from such a host.
//!
//! `--enforce` exits non-zero when a gate fails or could not be measured.
//! Only gates the operator switched off with `--skip-browser-labs` are
//! skipped. The startup verdict is described in [`ae_testing::startup`].
//!
//! `--negative-control` runs the memory lab with one leaked document per tab
//! and the startup lab against a page whose first paint is synchronously
//! delayed, exiting zero only when both deliberate breaks turn their gates
//! red.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::energy::{EnergySample, audit_tab_mix, check_background_throttle};
use ae_testing::frame::{
    FRAME_TRACE_FRAMES, FRAME_TRACE_RATES_HZ, FrameTrace, check_zero_drops, run_scroll_trace,
};
use ae_testing::memory::{
    AUX_PER_TAB_PSS_BUDGET_BYTES, AuxBrowserConfig, ChromeConfig, FIXTURE_PAGE_BYTES,
    FixtureServer, LAB_TABS_PER_PARTITION, MEMORY_LAB_WORKAROUNDS, MEMORY_TAB_COUNTS, MemoryError,
    MemoryGateVerdict, MemoryRow, SettleConfig, check_host_room, evaluate_memory_gate,
    fixture_page_html, host_room_bytes, locate_workspace_binary, measure_aux_tabs,
    measure_chrome_tabs,
};
use ae_testing::perf::{PerfReport, PerfRunOptions, local_workload, run_workload};
use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, HostInfo, ReceiptCounts, ReferenceInfo,
    SelectionInfo, SelectionKind, now_rfc3339_utc, probe_git, probe_host, sha256_file,
    write_receipt_for_report,
};
use ae_testing::startup::{
    COLD_START_BUDGET_NS, CONTROL_DELAY_MS, PageCacheMode, SPARE_ASSIGN_BUDGET_NS,
    STARTUP_MIN_LAUNCHES, SpareAssignSample, StartupError, StartupRun, StartupVerdict,
    check_spare_assign, check_startup_budget, control_page_html, locate_renderer_binary,
    run_startup_series, sample_spare_assign, startup_page_html,
};

/// Stable schema identifier of the lab evidence document.
const LAB_SCHEMA: &str = "aux-engine-perf-lab/2";

/// Path the memory fixture page is served at.
const MEMORY_PAGE_PATH: &str = "/memlab/article.html";

/// Path the startup page is served at.
const STARTUP_PAGE_PATH: &str = "/startlab/page.html";

/// Path the delayed negative-control startup page is served at.
const STARTUP_CONTROL_PATH: &str = "/startlab/control.html";

/// How the run exits: report only, enforce gates, or prove the deliberate
/// break turns the gates red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitPolicy {
    Report,
    Enforce,
    NegativeControl,
}

struct LabArgs {
    out: PathBuf,
    exit_policy: ExitPolicy,
    options: PerfRunOptions,
    shell_bin: Option<PathBuf>,
    renderer_bin: Option<PathBuf>,
    chrome_bin: Option<PathBuf>,
    chromedriver_bin: Option<PathBuf>,
    chrome_headless: bool,
    skip_browser_labs: bool,
    launches: usize,
}

impl LabArgs {
    const fn negative_control(&self) -> bool {
        matches!(self.exit_policy, ExitPolicy::NegativeControl)
    }
}

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "perf-lab: {message}");
        std::process::exit(1);
    }
}

#[allow(clippy::too_many_lines)]
fn parse_args(args: &[String]) -> Result<LabArgs, String> {
    let mut out = None;
    let mut exit_policy = ExitPolicy::Report;
    let mut iterations = PerfRunOptions::default().iterations;
    let mut warmup = PerfRunOptions::default().warmup;
    let mut shell_bin = None;
    let mut renderer_bin = None;
    let mut chrome_bin = None;
    let mut chromedriver_bin = None;
    let mut chrome_headless = false;
    let mut skip_browser_labs = false;
    let mut launches = STARTUP_MIN_LAUNCHES;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(args.get(index).ok_or("missing --out value")?));
            }
            "--enforce" => {
                if exit_policy == ExitPolicy::Report {
                    exit_policy = ExitPolicy::Enforce;
                }
            }
            "--iterations" => {
                index += 1;
                iterations = parse_positive(
                    args.get(index).ok_or("missing --iterations value")?,
                    "--iterations",
                )?;
            }
            "--warmup" => {
                index += 1;
                warmup = parse_count(args.get(index).ok_or("missing --warmup value")?, "--warmup")?;
            }
            "--shell-bin" => {
                index += 1;
                shell_bin = Some(PathBuf::from(
                    args.get(index).ok_or("missing --shell-bin value")?,
                ));
            }
            "--renderer-bin" => {
                index += 1;
                renderer_bin = Some(PathBuf::from(
                    args.get(index).ok_or("missing --renderer-bin value")?,
                ));
            }
            "--chrome-bin" => {
                index += 1;
                chrome_bin = Some(PathBuf::from(
                    args.get(index).ok_or("missing --chrome-bin value")?,
                ));
            }
            "--chromedriver-bin" => {
                index += 1;
                chromedriver_bin = Some(PathBuf::from(
                    args.get(index).ok_or("missing --chromedriver-bin value")?,
                ));
            }
            "--chrome-headless" => chrome_headless = true,
            "--skip-browser-labs" => skip_browser_labs = true,
            "--negative-control" => exit_policy = ExitPolicy::NegativeControl,
            "--launches" => {
                index += 1;
                launches = parse_positive(
                    args.get(index).ok_or("missing --launches value")?,
                    "--launches",
                )?;
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(LabArgs {
        out: out.ok_or("missing --out")?,
        exit_policy,
        options: PerfRunOptions { iterations, warmup },
        shell_bin,
        renderer_bin,
        chrome_bin,
        chromedriver_bin,
        chrome_headless,
        skip_browser_labs,
        launches,
    })
}

fn parse_positive(value: &str, flag: &str) -> Result<usize, String> {
    let count = parse_count(value, flag)?;
    if count == 0 {
        return Err(format!("{flag} must be a positive integer"));
    }
    Ok(count)
}

fn parse_count(value: &str, flag: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("{flag} must be a non-negative integer"))
}

struct Gate {
    name: &'static str,
    state: GateState,
}

enum GateState {
    Pass,
    Fail(String),
    /// The lab could not judge the gate; enforcement must not take that for
    /// a pass.
    Unmeasured(String),
    /// The operator switched this gate off.
    Skipped(String),
    /// Measured on a virtualized host: the comparison is recorded as a smoke
    /// test and never as a claim against the reference browser.
    Smoke(String),
}

impl GateState {
    fn json(&self) -> JsonValue {
        let (result, detail) = match self {
            Self::Pass => return JsonValue::String("pass".to_owned()),
            Self::Fail(detail) => ("fail", detail),
            Self::Unmeasured(detail) => ("unmeasured", detail),
            Self::Skipped(detail) => ("skipped", detail),
            Self::Smoke(detail) => ("smoke_no_claim", detail),
        };
        JsonValue::Object(BTreeMap::from([
            ("result".to_owned(), JsonValue::String(result.to_owned())),
            ("detail".to_owned(), JsonValue::String(detail.clone())),
        ]))
    }

    const fn blocks(&self) -> bool {
        matches!(self, Self::Fail(_) | Self::Unmeasured(_))
    }
}

/// Everything the memory lab measured, for the document and the receipt.
struct MemoryLabOutcome {
    aux_rows: Vec<MemoryRow>,
    /// The negative control's run without the leak.
    clean: Option<CleanRun>,
    chrome_rows: Option<Vec<MemoryRow>>,
    chrome_flags: Vec<String>,
    chrome_version: Option<String>,
    chrome_sha256: Option<String>,
    /// The verdict over the rows, or why the browser did not complete the
    /// workload.
    verdict: Result<MemoryGateVerdict, String>,
    leaked: bool,
}

/// One Aux series and its verdict.
struct CleanRun {
    rows: Vec<MemoryRow>,
    verdict: Result<MemoryGateVerdict, String>,
}

/// Everything the startup lab measured.
struct StartupLabOutcome {
    /// Cold-cache launches, when the host could drop the page cache.
    cold: Option<StartupRun>,
    /// Why cold launches could not run, when they could not.
    cold_unavailable: Option<String>,
    /// Warm-cache launches.
    warm: StartupRun,
    /// Delayed-page control launches (negative-control mode only).
    control: Option<StartupRun>,
    /// Launches per series.
    launches: usize,
}

struct LabInputs {
    /// `--skip-browser-labs` was given.
    browser_labs_skipped: bool,
    startup: Option<StartupLabOutcome>,
    startup_unavailable: Option<String>,
    spare: Option<SpareAssignSample>,
    memory: Option<MemoryLabOutcome>,
    memory_unavailable: Option<String>,
    frames: Vec<FrameTrace>,
    energy: Vec<EnergySample>,
    host: HostInfo,
}

fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let host = probe_host();

    let workload = local_workload();
    let report = run_workload(&workload, parsed.options).map_err(|error| error.to_string())?;
    let spare = match locate_renderer_binary() {
        Ok(binary) => Some(sample_spare_assign(&binary).map_err(|error| error.to_string())?),
        Err(_) => None,
    };
    let (startup, startup_unavailable) = run_startup_lab(&parsed)?;
    let (memory, memory_unavailable) = run_memory_lab(&parsed)?;
    let mut frames = Vec::with_capacity(FRAME_TRACE_RATES_HZ.len());
    for hz in FRAME_TRACE_RATES_HZ {
        frames.push(run_scroll_trace(hz, FRAME_TRACE_FRAMES).map_err(|error| error.to_string())?);
    }
    let mixes: [(usize, usize); 3] = [(1, 9), (2, 48), (1, 199)];
    let mut energy = Vec::with_capacity(mixes.len());
    for (active, occluded) in mixes {
        energy.push(audit_tab_mix(active, occluded).map_err(|error| error.to_string())?);
    }
    let inputs = LabInputs {
        browser_labs_skipped: parsed.skip_browser_labs,
        startup,
        startup_unavailable,
        spare,
        memory,
        memory_unavailable,
        frames,
        energy,
        host,
    };

    let gates = evaluate_gates(&inputs);
    let ended_at = now_rfc3339_utc();
    let document = lab_json(&parsed, &report, &inputs, &gates);
    write_json(&parsed.out, &document)?;
    emit_lab_receipt(
        &parsed, &inputs, &gates, args, started_at, ended_at, git_state,
    )?;
    print_summary(&report, &inputs, &gates);

    finish(&parsed, &inputs, &gates)
}

/// Applies `--enforce` and `--negative-control` exit semantics.
fn finish(parsed: &LabArgs, inputs: &LabInputs, gates: &[Gate]) -> Result<(), String> {
    if parsed.negative_control() {
        return check_negative_controls(inputs);
    }
    if parsed.exit_policy == ExitPolicy::Enforce {
        let blocked: Vec<String> = gates
            .iter()
            .filter(|gate| gate.state.blocks())
            .map(|gate| match gate.state {
                GateState::Unmeasured(_) => format!("{} (unmeasured)", gate.name),
                _ => gate.name.to_owned(),
            })
            .collect();
        if !blocked.is_empty() {
            return Err(format!("lab gates blocked: {}", blocked.join(", ")));
        }
    }
    Ok(())
}

/// Verifies both deliberate breaks turned their gates red, judging each even
/// when the other failed.
fn check_negative_controls(inputs: &LabInputs) -> Result<(), String> {
    let leak = inputs.memory.as_ref().map_or_else(
        || Err("negative control needs the memory lab to run".to_owned()),
        check_leak_control,
    );
    let delay = check_delay_control(inputs);
    for (control, result) in [("leaked-document", &leak), ("delayed-page", &delay)] {
        if result.is_ok() {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(
                out,
                "perf-lab: the {control} control turned its gate red (as it must)"
            );
        }
    }
    let failures: Vec<String> = [leak, delay].into_iter().filter_map(Result::err).collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// The delayed page has to slow the measured start and miss the budget.
fn check_delay_control(inputs: &LabInputs) -> Result<(), String> {
    let Some(startup) = &inputs.startup else {
        return Err("negative control needs the startup lab to run".to_owned());
    };
    let Some(control) = &startup.control else {
        return Err("negative control needs the delayed-page startup series".to_owned());
    };
    if check_startup_budget(control) {
        return Err(format!(
            "negative control failed: the {CONTROL_DELAY_MS}ms-delayed page stayed inside \
             the startup budget"
        ));
    }
    // Sensitivity holds on a disturbed host too: the injected delay dwarfs
    // its noise.
    let control_p50 = control.percentile_wall_ns(50);
    let warm_p50 = startup.warm.percentile_wall_ns(50);
    let injected_ns = CONTROL_DELAY_MS.saturating_mul(1_000_000);
    if control_p50 < warm_p50.saturating_add(injected_ns / 2) {
        return Err(format!(
            "negative control failed: delayed-page p50 {control_p50}ns grew less than \
             half the injected {injected_ns}ns over the warm p50 {warm_p50}ns"
        ));
    }
    Ok(())
}

/// The leak has to be what turns the memory gate red: a browser that is over
/// budget without it, or that cannot complete the workload, proves nothing.
fn check_leak_control(memory: &MemoryLabOutcome) -> Result<(), String> {
    let Some(clean) = &memory.clean else {
        return Err("negative control needs a run without the leak".to_owned());
    };
    for (run, verdict) in [("clean", &clean.verdict), ("leaked", &memory.verdict)] {
        if let Err(failure) = verdict {
            return Err(format!(
                "negative control failed: the {run} run did not complete: {failure}"
            ));
        }
    }
    if clean.verdict.as_ref().is_ok_and(|verdict| verdict.red) {
        return Err(
            "negative control failed: the gate is already red without the leak, so the leak \
             proves nothing"
                .to_owned(),
        );
    }
    if memory.verdict.as_ref().is_ok_and(|verdict| !verdict.red) {
        return Err(
            "negative control failed: one leaked document per tab did not turn the memory gate red"
                .to_owned(),
        );
    }
    Ok(())
}

/// Runs the real startup lab (process launch to first presented frame).
fn run_startup_lab(
    parsed: &LabArgs,
) -> Result<(Option<StartupLabOutcome>, Option<String>), String> {
    if parsed.skip_browser_labs {
        return Ok((None, Some("--skip-browser-labs".to_owned())));
    }
    let aux = match resolve_aux_config(parsed) {
        Ok(config) => config,
        Err(error) => {
            if parsed.negative_control() {
                return Err(error.to_string());
            }
            return Ok((None, Some(error.to_string())));
        }
    };
    let server = FixtureServer::start(vec![
        (STARTUP_PAGE_PATH.to_owned(), startup_page_html()),
        (
            STARTUP_CONTROL_PATH.to_owned(),
            control_page_html(CONTROL_DELAY_MS),
        ),
    ])
    .map_err(|error| error.to_string())?;
    let url = server.url(STARTUP_PAGE_PATH);
    let launches = parsed.launches;
    let warm = run_startup_series(&aux, &url, launches, PageCacheMode::Warm)
        .map_err(|error| error.to_string())?;
    let (cold, cold_unavailable) =
        match run_startup_series(&aux, &url, launches, PageCacheMode::Cold) {
            Ok(run) => (Some(run), None),
            Err(StartupError::ColdCacheUnavailable(reason)) => (None, Some(reason)),
            Err(error) => return Err(error.to_string()),
        };
    let control = if parsed.negative_control() {
        let control_url = server.url(STARTUP_CONTROL_PATH);
        Some(
            run_startup_series(&aux, &control_url, launches, PageCacheMode::Warm)
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    Ok((
        Some(StartupLabOutcome {
            cold,
            cold_unavailable,
            warm,
            control,
            launches,
        }),
        None,
    ))
}

/// Runs the real multi-tab memory lab; `Ok((None, Some(reason)))` records an
/// unmeasured lab with its reason instead of silently passing.
fn run_memory_lab(parsed: &LabArgs) -> Result<(Option<MemoryLabOutcome>, Option<String>), String> {
    if parsed.skip_browser_labs {
        return Ok((None, Some("--skip-browser-labs".to_owned())));
    }
    let aux = match resolve_aux_config(parsed) {
        Ok(config) => config,
        Err(error) => {
            if parsed.negative_control() {
                return Err(error.to_string());
            }
            return Ok((None, Some(error.to_string())));
        }
    };
    let server = FixtureServer::start(vec![(
        MEMORY_PAGE_PATH.to_owned(),
        fixture_page_html(FIXTURE_PAGE_BYTES),
    )])
    .map_err(|error| error.to_string())?;
    let url = server.url(MEMORY_PAGE_PATH);
    let settle = SettleConfig::default();
    let leak = parsed.negative_control();

    let clean = leak.then(|| {
        let (rows, failure) = measure_aux_series(&aux, &url, &settle, false);
        CleanRun {
            verdict: judge_series(&rows, failure, None),
            rows,
        }
    });
    // A browser that cannot complete the clean run is not run again.
    let (aux_rows, failure) = match &clean {
        Some(CleanRun {
            verdict: Err(failure),
            ..
        }) => (Vec::new(), Some(failure.clone())),
        _ => measure_aux_series(&aux, &url, &settle, leak),
    };

    let mut chrome_rows = None;
    let mut chrome_flags = Vec::new();
    let mut chrome_version = None;
    let mut chrome_sha256 = None;
    if let Some(config) = &resolve_chrome_config(parsed)
        && !leak
        && failure.is_none()
    {
        let mut rows = Vec::with_capacity(MEMORY_TAB_COUNTS.len());
        for tabs in MEMORY_TAB_COUNTS {
            rows.push(
                measure_chrome_tabs(config, &url, tabs, &settle)
                    .map_err(|error| error.to_string())?,
            );
        }
        chrome_rows = Some(rows);
        chrome_flags = chrome_flag_list(config);
        chrome_version = probe_chrome_version(&config.chrome_bin);
        chrome_sha256 = sha256_file(&config.chrome_bin).ok();
    }
    Ok((
        Some(MemoryLabOutcome {
            verdict: judge_series(&aux_rows, failure, chrome_rows.as_deref()),
            aux_rows,
            clean,
            chrome_rows,
            chrome_flags,
            chrome_version,
            chrome_sha256,
            leaked: leak,
        }),
        None,
    ))
}

/// Measures Aux at every tab count, stopping at the first the browser does
/// not complete and saying why.
fn measure_aux_series(
    aux: &AuxBrowserConfig,
    url: &str,
    settle: &SettleConfig,
    leak: bool,
) -> (Vec<MemoryRow>, Option<String>) {
    let mut rows = Vec::with_capacity(MEMORY_TAB_COUNTS.len());
    for tabs in MEMORY_TAB_COUNTS {
        let measured = check_host_room(&rows, tabs, host_room_bytes())
            .and_then(|()| measure_aux_tabs(aux, url, tabs, settle, leak));
        match measured {
            Ok(row) => rows.push(row),
            Err(error) => return (rows, Some(format!("at {tabs} tabs: {error}"))),
        }
    }
    (rows, None)
}

fn judge_series(
    rows: &[MemoryRow],
    failure: Option<String>,
    chrome: Option<&[MemoryRow]>,
) -> Result<MemoryGateVerdict, String> {
    match failure {
        Some(failure) => Err(failure),
        None => evaluate_memory_gate(rows, chrome, AUX_PER_TAB_PSS_BUDGET_BYTES)
            .map_err(|error| error.to_string()),
    }
}

fn resolve_aux_config(parsed: &LabArgs) -> Result<AuxBrowserConfig, MemoryError> {
    let shell_bin = match &parsed.shell_bin {
        Some(path) => path.clone(),
        None => locate_workspace_binary("ae-shell")?,
    };
    let renderer_bin = match &parsed.renderer_bin {
        Some(path) => path.clone(),
        None => locate_workspace_binary("ae-renderer")?,
    };
    Ok(AuxBrowserConfig {
        shell_bin,
        renderer_bin,
    })
}

fn resolve_chrome_config(parsed: &LabArgs) -> Option<ChromeConfig> {
    match (&parsed.chrome_bin, &parsed.chromedriver_bin) {
        (Some(chrome_bin), Some(chromedriver_bin)) => Some(ChromeConfig {
            chrome_bin: chrome_bin.clone(),
            chromedriver_bin: chromedriver_bin.clone(),
            headless: parsed.chrome_headless,
        }),
        _ => None,
    }
}

fn chrome_flag_list(config: &ChromeConfig) -> Vec<String> {
    let mut flags = vec!["--disable-field-trial-config".to_owned()];
    if config.headless {
        flags.push("--headless=new".to_owned());
    }
    flags
}

fn probe_chrome_version(chrome_bin: &std::path::Path) -> Option<String> {
    let output = std::process::Command::new(chrome_bin)
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn is_virtualized(host: &HostInfo) -> bool {
    host.virtualized.unwrap_or(false)
}

fn evaluate_gates(inputs: &LabInputs) -> Vec<Gate> {
    let mut gates = Vec::new();
    push_startup_gates(&mut gates, inputs);
    gates.push(match &inputs.spare {
        Some(sample) => Gate {
            name: "spare_assign_lt_5ms",
            state: if check_spare_assign(sample) {
                GateState::Pass
            } else {
                GateState::Fail(format!("assign {}ns exceeds 5ms", sample.assign_ns))
            },
        },
        None => Gate {
            name: "spare_assign_lt_5ms",
            state: GateState::Unmeasured("ae-renderer binary not built".to_owned()),
        },
    });
    push_memory_gates(&mut gates, inputs);
    let dropped: u64 = inputs.frames.iter().map(|trace| trace.dropped).sum();
    gates.push(Gate {
        name: "frames_zero_drops_60_120_240hz",
        state: if dropped == 0 && inputs.frames.iter().all(check_zero_drops) {
            GateState::Pass
        } else {
            GateState::Fail(format!("{dropped} scheduler drops"))
        },
    });
    gates.push(Gate {
        name: "energy_background_throttle",
        state: if inputs.energy.iter().all(check_background_throttle) {
            GateState::Pass
        } else {
            GateState::Fail("occluded tabs exceed the coalesced budget".to_owned())
        },
    });
    gates
}

/// The state of a browser lab gate that produced no measurement.
fn absent_lab_state(inputs: &LabInputs, reason: String) -> GateState {
    if inputs.browser_labs_skipped {
        GateState::Skipped(reason)
    } else {
        GateState::Unmeasured(reason)
    }
}

fn push_startup_gates(gates: &mut Vec<Gate>, inputs: &LabInputs) {
    let Some(startup) = &inputs.startup else {
        let reason = inputs
            .startup_unavailable
            .clone()
            .unwrap_or_else(|| "startup lab did not run".to_owned());
        for name in ["startup_cold_p50_lt_150ms", "startup_warm_p50_lt_150ms"] {
            gates.push(Gate {
                name,
                state: absent_lab_state(inputs, reason.clone()),
            });
        }
        return;
    };
    gates.push(Gate {
        name: "startup_cold_p50_lt_150ms",
        state: startup_gate_state(
            startup,
            startup.cold.as_ref(),
            startup.cold_unavailable.as_deref(),
        ),
    });
    gates.push(Gate {
        name: "startup_warm_p50_lt_150ms",
        state: startup_gate_state(startup, Some(&startup.warm), None),
    });
}

fn startup_gate_state(
    outcome: &StartupLabOutcome,
    run: Option<&StartupRun>,
    unavailable: Option<&str>,
) -> GateState {
    let Some(run) = run else {
        return GateState::Unmeasured(unavailable.unwrap_or("series did not run").to_owned());
    };
    if outcome.launches < STARTUP_MIN_LAUNCHES {
        return GateState::Unmeasured(format!(
            "only {} launches; the gate needs at least {STARTUP_MIN_LAUNCHES}",
            outcome.launches
        ));
    }
    let measured = format!(
        "{} p50 {}ns over {} launches against the {COLD_START_BUDGET_NS}ns budget, \
         with {:.1}% of CPU withheld from the host probes",
        run.mode.label(),
        run.percentile_wall_ns(50),
        run.samples.len(),
        run.host_withheld_fraction() * 100.0
    );
    match run.verdict() {
        StartupVerdict::Pass => GateState::Pass,
        StartupVerdict::Fail => GateState::Fail(measured),
        StartupVerdict::Unmeasured => GateState::Unmeasured(format!(
            "{measured}: the host disturbance could explain the excess"
        )),
    }
}

fn push_memory_gates(gates: &mut Vec<Gate>, inputs: &LabInputs) {
    let Some(memory) = &inputs.memory else {
        let reason = inputs
            .memory_unavailable
            .clone()
            .unwrap_or_else(|| "memory lab did not run".to_owned());
        for name in ["memory_pss_per_tab_budget", "memory_pss_le_70pct_chrome"] {
            gates.push(Gate {
                name,
                state: absent_lab_state(inputs, reason.clone()),
            });
        }
        return;
    };
    let verdict = match &memory.verdict {
        Ok(verdict) => verdict,
        Err(failure) => {
            gates.push(Gate {
                name: "memory_pss_per_tab_budget",
                state: GateState::Fail(format!(
                    "the browser did not complete the workload {failure}"
                )),
            });
            gates.push(Gate {
                name: "memory_pss_le_70pct_chrome",
                state: GateState::Unmeasured("no complete Aux run to compare".to_owned()),
            });
            return;
        }
    };
    gates.push(Gate {
        name: "memory_pss_per_tab_budget",
        state: if verdict.within_budget {
            GateState::Pass
        } else {
            GateState::Fail(format!(
                "marginal {} bytes/tab exceeds the {AUX_PER_TAB_PSS_BUDGET_BYTES}-byte budget",
                verdict.aux_marginal_per_tab
            ))
        },
    });
    let ratio_state = match (verdict.within_ratio, is_virtualized(&inputs.host)) {
        (None, _) => GateState::Unmeasured(
            "needs the pinned Chrome (--chrome-bin, --chromedriver-bin) on this host".to_owned(),
        ),
        (Some(ok), true) => GateState::Smoke(format!(
            "virtualized host: raw aux={} chrome={:?} bytes/tab recorded, \
             within_ratio={ok}, no claim",
            verdict.aux_marginal_per_tab, verdict.chrome_marginal_per_tab
        )),
        (Some(true), false) => GateState::Pass,
        (Some(false), false) => GateState::Fail(format!(
            "aux marginal {} bytes/tab exceeds 70% of chrome marginal {:?}",
            verdict.aux_marginal_per_tab, verdict.chrome_marginal_per_tab
        )),
    };
    gates.push(Gate {
        name: "memory_pss_le_70pct_chrome",
        state: ratio_state,
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_lab_receipt(
    parsed: &LabArgs,
    inputs: &LabInputs,
    gates: &[Gate],
    argv: Vec<String>,
    started_at: String,
    ended_at: String,
    git_state: ae_testing::receipt::GitState,
) -> Result<(), String> {
    let (mut pass, mut fail, mut skip, mut unrun) = (0_u64, 0_u64, 0_u64, 0_u64);
    for gate in gates {
        match gate.state {
            GateState::Pass => pass += 1,
            GateState::Fail(_) => fail += 1,
            GateState::Skipped(_) | GateState::Smoke(_) => skip += 1,
            GateState::Unmeasured(_) => unrun += 1,
        }
    }
    let counts = ReceiptCounts::from_buckets(pass, fail, 0, 0, 0, skip, unrun, 0)
        .map_err(|error| error.to_string())?;
    let reference = inputs.memory.as_ref().and_then(|memory| {
        memory.chrome_rows.as_ref().map(|_| ReferenceInfo {
            name: "chrome-for-testing".to_owned(),
            version: memory.chrome_version.clone(),
            sha256: memory.chrome_sha256.clone(),
            flags: memory.chrome_flags.clone(),
        })
    });
    let gate_name = if parsed.negative_control() {
        "perf-lab/memory-negative-control"
    } else {
        "perf-lab/local"
    };
    write_receipt_for_report(
        &parsed.out,
        EmitReceiptParams {
            gate: gate_name.to_owned(),
            argv,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("perf-lab-local"),
            selection: SelectionInfo {
                kind: SelectionKind::Full,
                expression: selection_label(inputs),
                inventory_count: Some(counts.total),
            },
            counts,
            tolerance: JsonValue::Null,
            timeout_ms: None,
            process_model: "multi-process".to_owned(),
            reference,
            design: Some(DesignInfo {
                runs: Some(u64::try_from(parsed.options.iterations).unwrap_or(1)),
                launches: Some(1),
                order: Some("fixed".to_owned()),
                seed: None,
            }),
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn lab_json(parsed: &LabArgs, report: &PerfReport, inputs: &LabInputs, gates: &[Gate]) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(LAB_SCHEMA.to_owned()),
    );
    root.insert(
        "host".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "os".to_owned(),
                JsonValue::String(std::env::consts::OS.to_owned()),
            ),
            (
                "arch".to_owned(),
                JsonValue::String(std::env::consts::ARCH.to_owned()),
            ),
            (
                "virtualized".to_owned(),
                inputs
                    .host
                    .virtualized
                    .map_or(JsonValue::Null, JsonValue::Bool),
            ),
        ])),
    );
    root.insert("workload".to_owned(), workload_json(report));
    root.insert("startup_lab".to_owned(), startup_lab_json(inputs));
    root.insert(
        "spare".to_owned(),
        inputs.spare.as_ref().map_or(
            JsonValue::Object(BTreeMap::from([(
                "measured".to_owned(),
                JsonValue::Bool(false),
            )])),
            |sample| {
                JsonValue::Object(BTreeMap::from([
                    ("measured".to_owned(), JsonValue::Bool(true)),
                    ("assign_ns".to_owned(), number_u64(sample.assign_ns)),
                    ("spawn_ns".to_owned(), number_u64(sample.spawn_ns)),
                    ("budget_ns".to_owned(), number_u64(SPARE_ASSIGN_BUDGET_NS)),
                    (
                        "pass".to_owned(),
                        JsonValue::Bool(check_spare_assign(sample)),
                    ),
                ]))
            },
        ),
    );
    root.insert("memory_lab".to_owned(), memory_lab_json(inputs));
    root.insert(
        "frames".to_owned(),
        JsonValue::Array(inputs.frames.iter().map(frame_json).collect()),
    );
    root.insert(
        "energy".to_owned(),
        JsonValue::Array(inputs.energy.iter().map(energy_json).collect()),
    );
    root.insert(
        "gates".to_owned(),
        JsonValue::Object(
            gates
                .iter()
                .map(|gate| (gate.name.to_owned(), gate.state.json()))
                .collect(),
        ),
    );
    root.insert(
        "enforce".to_owned(),
        JsonValue::Bool(parsed.exit_policy == ExitPolicy::Enforce),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

/// Labels the receipt with the engine limits the memory lab works around, so
/// that a reader of the receipt alone knows what its figures were taken under.
fn selection_label(inputs: &LabInputs) -> Option<String> {
    inputs.memory.as_ref().map(|_| {
        format!(
            "memory lab workarounds: {}",
            MEMORY_LAB_WORKAROUNDS.join("; ")
        )
    })
}

fn startup_lab_json(inputs: &LabInputs) -> JsonValue {
    let Some(startup) = &inputs.startup else {
        return JsonValue::Object(BTreeMap::from([
            ("measured".to_owned(), JsonValue::Bool(false)),
            (
                "reason".to_owned(),
                JsonValue::String(
                    inputs
                        .startup_unavailable
                        .clone()
                        .unwrap_or_else(|| "startup lab did not run".to_owned()),
                ),
            ),
        ]));
    };
    let mut object = BTreeMap::from([
        ("measured".to_owned(), JsonValue::Bool(true)),
        ("launches".to_owned(), usize_number(startup.launches)),
        ("budget_ns".to_owned(), number_u64(COLD_START_BUDGET_NS)),
        ("warm".to_owned(), startup_run_json(&startup.warm)),
    ]);
    match (&startup.cold, &startup.cold_unavailable) {
        (Some(run), _) => {
            object.insert("cold".to_owned(), startup_run_json(run));
        }
        (None, reason) => {
            object.insert(
                "cold_unavailable".to_owned(),
                JsonValue::String(
                    reason
                        .clone()
                        .unwrap_or_else(|| "cold series did not run".to_owned()),
                ),
            );
        }
    }
    if let Some(control) = &startup.control {
        object.insert("negative_control".to_owned(), startup_run_json(control));
        object.insert(
            "negative_control_delay_ms".to_owned(),
            number_u64(CONTROL_DELAY_MS),
        );
    }
    JsonValue::Object(object)
}

fn startup_run_json(run: &StartupRun) -> JsonValue {
    JsonValue::Object(BTreeMap::from([
        (
            "mode".to_owned(),
            JsonValue::String(run.mode.label().to_owned()),
        ),
        ("requested".to_owned(), usize_number(run.requested)),
        (
            "verdict".to_owned(),
            JsonValue::String(run.verdict().label().to_owned()),
        ),
        (
            "host_probe_steal".to_owned(),
            JsonValue::Array(
                run.host_probes
                    .iter()
                    .map(|share| share.map_or(JsonValue::Null, JsonValue::Number))
                    .collect(),
            ),
        ),
        (
            "host_withheld_fraction".to_owned(),
            JsonValue::Number(run.host_withheld_fraction()),
        ),
        (
            "steal_cpu_fraction".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| {
                        sample
                            .steal_fraction
                            .map_or(JsonValue::Null, JsonValue::Number)
                    })
                    .collect(),
            ),
        ),
        (
            "host_steal_ticks".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| sample.steal_ticks.map_or(JsonValue::Null, number_u64))
                    .collect(),
            ),
        ),
        (
            "run_delay_ns".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| sample.run_delay_ns.map_or(JsonValue::Null, number_u64))
                    .collect(),
            ),
        ),
        (
            "wall_ns".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| number_u64(sample.wall_ns))
                    .collect(),
            ),
        ),
        (
            "presented_to".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| JsonValue::String(sample.surface.label().to_owned()))
                    .collect(),
            ),
        ),
        (
            "internal_ns".to_owned(),
            JsonValue::Array(
                run.samples
                    .iter()
                    .map(|sample| sample.internal_ns.map_or(JsonValue::Null, number_u64))
                    .collect(),
            ),
        ),
        ("p50_ns".to_owned(), number_u64(run.percentile_wall_ns(50))),
        ("p95_ns".to_owned(), number_u64(run.percentile_wall_ns(95))),
        (
            "pass".to_owned(),
            JsonValue::Bool(check_startup_budget(run)),
        ),
    ]))
}

fn memory_lab_json(inputs: &LabInputs) -> JsonValue {
    let Some(memory) = &inputs.memory else {
        return JsonValue::Object(BTreeMap::from([
            ("measured".to_owned(), JsonValue::Bool(false)),
            (
                "reason".to_owned(),
                JsonValue::String(
                    inputs
                        .memory_unavailable
                        .clone()
                        .unwrap_or_else(|| "memory lab did not run".to_owned()),
                ),
            ),
        ]));
    };
    let mut object = BTreeMap::from([
        ("measured".to_owned(), JsonValue::Bool(true)),
        ("page_bytes".to_owned(), usize_number(FIXTURE_PAGE_BYTES)),
        (
            "tabs_per_partition".to_owned(),
            usize_number(LAB_TABS_PER_PARTITION),
        ),
        (
            "workarounds".to_owned(),
            JsonValue::Array(
                MEMORY_LAB_WORKAROUNDS
                    .iter()
                    .map(|text| JsonValue::String((*text).to_owned()))
                    .collect(),
            ),
        ),
        (
            "page_path".to_owned(),
            JsonValue::String(MEMORY_PAGE_PATH.to_owned()),
        ),
        (
            "budget_per_tab_bytes".to_owned(),
            number_u64(AUX_PER_TAB_PSS_BUDGET_BYTES),
        ),
        (
            "negative_control_leak".to_owned(),
            JsonValue::Bool(memory.leaked),
        ),
        (
            "aux_rows".to_owned(),
            JsonValue::Array(memory.aux_rows.iter().map(memory_row_json).collect()),
        ),
    ]);
    verdict_json(&mut object, "", &memory.verdict);
    if let Some(clean) = &memory.clean {
        object.insert(
            "clean_rows".to_owned(),
            JsonValue::Array(clean.rows.iter().map(memory_row_json).collect()),
        );
        verdict_json(&mut object, "clean_", &clean.verdict);
    }
    if let Some(rows) = &memory.chrome_rows {
        chrome_json(&mut object, memory, rows, is_virtualized(&inputs.host));
    }
    JsonValue::Object(object)
}

/// Adds what one series came to, its keys starting with `prefix`.
fn verdict_json(
    object: &mut BTreeMap<String, JsonValue>,
    prefix: &str,
    verdict: &Result<MemoryGateVerdict, String>,
) {
    let fields = match verdict {
        Ok(verdict) => vec![
            (
                "aux_marginal_per_tab_bytes",
                number_u64(verdict.aux_marginal_per_tab),
            ),
            ("within_budget", JsonValue::Bool(verdict.within_budget)),
            ("red", JsonValue::Bool(verdict.red)),
        ],
        Err(failure) => vec![
            ("failure", JsonValue::String(failure.clone())),
            ("red", JsonValue::Bool(true)),
        ],
    };
    for (key, value) in fields {
        object.insert(format!("{prefix}{key}"), value);
    }
}

/// Adds the Chrome comparison to the memory lab's object.
fn chrome_json(
    object: &mut BTreeMap<String, JsonValue>,
    memory: &MemoryLabOutcome,
    rows: &[MemoryRow],
    virtualized: bool,
) {
    object.insert(
        "chrome_rows".to_owned(),
        JsonValue::Array(rows.iter().map(memory_row_json).collect()),
    );
    object.insert(
        "chrome_marginal_per_tab_bytes".to_owned(),
        memory
            .verdict
            .as_ref()
            .ok()
            .and_then(|verdict| verdict.chrome_marginal_per_tab)
            .map_or(JsonValue::Null, number_u64),
    );
    object.insert(
        "within_ratio".to_owned(),
        memory
            .verdict
            .as_ref()
            .ok()
            .and_then(|verdict| verdict.within_ratio)
            .map_or(JsonValue::Null, JsonValue::Bool),
    );
    object.insert(
        "chrome_flags".to_owned(),
        JsonValue::Array(
            memory
                .chrome_flags
                .iter()
                .map(|flag| JsonValue::String(flag.clone()))
                .collect(),
        ),
    );
    object.insert(
        "chrome_version".to_owned(),
        memory
            .chrome_version
            .clone()
            .map_or(JsonValue::Null, JsonValue::String),
    );
    object.insert(
        "claim".to_owned(),
        JsonValue::String(if virtualized {
            "refused-virtualized-host".to_owned()
        } else {
            "bare-metal".to_owned()
        }),
    );
}

fn memory_row_json(row: &MemoryRow) -> JsonValue {
    JsonValue::Object(BTreeMap::from([
        ("tabs".to_owned(), usize_number(row.tabs)),
        ("pss_bytes".to_owned(), number_u64(row.pss_bytes)),
        (
            "settle_samples".to_owned(),
            JsonValue::Array(row.samples.iter().map(|&s| number_u64(s)).collect()),
        ),
        (
            "host_steal_ticks".to_owned(),
            row.steal_ticks.map_or(JsonValue::Null, number_u64),
        ),
    ]))
}

fn workload_json(report: &PerfReport) -> JsonValue {
    let scenarios = report
        .scenarios
        .iter()
        .map(|scenario| {
            JsonValue::Object(BTreeMap::from([
                ("name".to_owned(), JsonValue::String(scenario.name.clone())),
                (
                    "operations_per_iteration".to_owned(),
                    number_u64(scenario.operations_per_iteration),
                ),
                (
                    "ops_per_sec".to_owned(),
                    JsonValue::Number(scenario.ops_per_sec),
                ),
                ("p50_ns".to_owned(), JsonValue::Number(scenario.p50_ns)),
                ("p99_ns".to_owned(), JsonValue::Number(scenario.p99_ns)),
            ]))
        })
        .collect();
    JsonValue::Object(BTreeMap::from([
        (
            "workload".to_owned(),
            JsonValue::String(report.workload.clone()),
        ),
        ("iterations".to_owned(), usize_number(report.iterations)),
        (
            "totals_ops_per_sec".to_owned(),
            JsonValue::Number(report.totals.ops_per_sec),
        ),
        (
            "totals_p50_ns".to_owned(),
            JsonValue::Number(report.totals.p50_ns),
        ),
        (
            "totals_p99_ns".to_owned(),
            JsonValue::Number(report.totals.p99_ns),
        ),
        ("scenarios".to_owned(), JsonValue::Array(scenarios)),
    ]))
}

fn frame_json(trace: &FrameTrace) -> JsonValue {
    JsonValue::Object(BTreeMap::from([
        ("hz".to_owned(), u32_number(trace.hz)),
        ("frames".to_owned(), number_u64(trace.frames)),
        ("dropped".to_owned(), number_u64(trace.dropped)),
        (
            "p50_step_ns".to_owned(),
            JsonValue::Number(trace.p50_step_ns),
        ),
        (
            "p99_step_ns".to_owned(),
            JsonValue::Number(trace.p99_step_ns),
        ),
        ("max_step_ns".to_owned(), number_u64(trace.max_step_ns)),
        (
            "mean_missing_tiles".to_owned(),
            JsonValue::Number(trace.mean_missing_tiles),
        ),
        (
            "zero_drops".to_owned(),
            JsonValue::Bool(check_zero_drops(trace)),
        ),
    ]))
}

fn energy_json(sample: &EnergySample) -> JsonValue {
    JsonValue::Object(BTreeMap::from([
        ("active_tabs".to_owned(), usize_number(sample.active_tabs)),
        (
            "occluded_tabs".to_owned(),
            usize_number(sample.occluded_tabs),
        ),
        (
            "cpu_ms_per_s".to_owned(),
            JsonValue::Number(sample.cpu_ms_per_s),
        ),
        (
            "wakeups_per_s".to_owned(),
            JsonValue::Number(sample.wakeups_per_s),
        ),
        (
            "throttled".to_owned(),
            JsonValue::Bool(check_background_throttle(sample)),
        ),
    ]))
}

#[allow(clippy::cast_precision_loss)]
fn number_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn u32_number(value: u32) -> JsonValue {
    JsonValue::Number(f64::from(value))
}

#[allow(clippy::cast_precision_loss)]
fn usize_number(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

fn write_json(path: &PathBuf, json: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(path, json).map_err(|error| format!("write {}: {error}", path.display()))
}

fn print_summary(report: &PerfReport, inputs: &LabInputs, gates: &[Gate]) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(
        stdout,
        "perf-lab: workload {} total {:.1} ops/s p50 {} p99 {}",
        report.workload,
        report.totals.ops_per_sec,
        micros(report.totals.p50_ns),
        micros(report.totals.p99_ns)
    );
    match &inputs.startup {
        Some(startup) => {
            print_startup_run(&mut stdout, &startup.warm);
            match (&startup.cold, &startup.cold_unavailable) {
                (Some(run), _) => print_startup_run(&mut stdout, run),
                (None, reason) => {
                    let _ = writeln!(
                        stdout,
                        "perf-lab: startup cold unavailable ({})",
                        reason.as_deref().unwrap_or("did not run")
                    );
                }
            }
        }
        None => {
            let _ = writeln!(
                stdout,
                "perf-lab: startup lab unmeasured ({})",
                inputs
                    .startup_unavailable
                    .as_deref()
                    .unwrap_or("did not run")
            );
        }
    }
    match &inputs.spare {
        Some(sample) => {
            let _ = writeln!(
                stdout,
                "perf-lab: spare assign {} (spawn {} reported, budget 5ms)",
                micros(u64_to_f64(sample.assign_ns)),
                micros(u64_to_f64(sample.spawn_ns))
            );
        }
        None => {
            let _ = writeln!(
                stdout,
                "perf-lab: spare assign skipped (no ae-renderer binary)"
            );
        }
    }
    print_memory_summary(&mut stdout, inputs);
    for trace in &inputs.frames {
        let _ = writeln!(
            stdout,
            "perf-lab: {}Hz x{} dropped {} p50 {}",
            trace.hz,
            trace.frames,
            trace.dropped,
            micros(trace.p50_step_ns)
        );
    }
    for gate in gates {
        let state = match &gate.state {
            GateState::Pass => "pass".to_owned(),
            GateState::Fail(detail) => format!("FAIL {detail}"),
            GateState::Unmeasured(detail) => format!("UNMEASURED ({detail})"),
            GateState::Skipped(detail) => format!("skipped ({detail})"),
            GateState::Smoke(detail) => format!("smoke, no claim ({detail})"),
        };
        let _ = writeln!(stdout, "perf-lab: gate {}: {state}", gate.name);
    }
}

fn print_startup_run(stdout: &mut impl std::io::Write, run: &StartupRun) {
    let _ = writeln!(
        stdout,
        "perf-lab: startup {} p50 {} over {} launches (budget 150ms, {:.1}% of CPU withheld from the host probes)",
        run.mode.label(),
        micros(u64_to_f64(run.percentile_wall_ns(50))),
        run.samples.len(),
        run.host_withheld_fraction() * 100.0
    );
}

fn print_memory_summary(stdout: &mut impl std::io::Write, inputs: &LabInputs) {
    let Some(memory) = &inputs.memory else {
        let _ = writeln!(
            stdout,
            "perf-lab: memory lab unmeasured ({})",
            inputs
                .memory_unavailable
                .as_deref()
                .unwrap_or("did not run")
        );
        return;
    };
    for row in &memory.aux_rows {
        let _ = writeln!(
            stdout,
            "perf-lab: aux {} tabs -> {} MiB tree PSS",
            row.tabs,
            row.pss_bytes >> 20
        );
    }
    if let Some(rows) = &memory.chrome_rows {
        for row in rows {
            let _ = writeln!(
                stdout,
                "perf-lab: chrome {} tabs -> {} MiB tree PSS",
                row.tabs,
                row.pss_bytes >> 20
            );
        }
    }
    let _ = match &memory.verdict {
        Ok(verdict) => writeln!(
            stdout,
            "perf-lab: aux marginal {} MiB/tab (budget {} MiB/tab){}",
            verdict.aux_marginal_per_tab >> 20,
            AUX_PER_TAB_PSS_BUDGET_BYTES >> 20,
            if is_virtualized(&inputs.host) {
                "; virtualized host: smoke only, no Chrome claim"
            } else {
                ""
            }
        ),
        Err(failure) => writeln!(stdout, "perf-lab: aux did not complete {failure}"),
    };
}

#[allow(clippy::cast_precision_loss)]
fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

fn micros(nanoseconds: f64) -> String {
    format!("{:.1}us", nanoseconds / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_testing::startup::{LaunchSample, Surface};

    #[test]
    fn rejects_unknown_arguments_and_bad_counts() {
        let args = ["perf_lab".to_owned(), "--bogus".to_owned(), "x".to_owned()];
        assert_eq!(
            parse_args(&args).err(),
            Some("unknown argument '--bogus'".to_owned())
        );
        let args = [
            "perf_lab".to_owned(),
            "--out".to_owned(),
            "o.json".to_owned(),
            "--iterations".to_owned(),
            "0".to_owned(),
        ];
        assert_eq!(
            parse_args(&args).err(),
            Some("--iterations must be a positive integer".to_owned())
        );
        let args = ["perf_lab".to_owned()];
        assert_eq!(parse_args(&args).err(), Some("missing --out".to_owned()));
    }

    #[test]
    fn parses_browser_lab_flags() -> Result<(), String> {
        let args = [
            "perf_lab".to_owned(),
            "--out".to_owned(),
            "o.json".to_owned(),
            "--shell-bin".to_owned(),
            "/x/ae-shell".to_owned(),
            "--renderer-bin".to_owned(),
            "/x/ae-renderer".to_owned(),
            "--chrome-bin".to_owned(),
            "/x/chrome".to_owned(),
            "--chromedriver-bin".to_owned(),
            "/x/chromedriver".to_owned(),
            "--chrome-headless".to_owned(),
            "--negative-control".to_owned(),
        ];
        let parsed = parse_args(&args)?;
        assert!(parsed.chrome_headless);
        assert!(parsed.negative_control());
        assert_eq!(parsed.shell_bin, Some(PathBuf::from("/x/ae-shell")));
        let chrome = resolve_chrome_config(&parsed)
            .ok_or_else(|| "chrome config should resolve".to_owned())?;
        assert!(chrome.headless);
        assert_eq!(chrome_flag_list(&chrome).len(), 2);
        Ok(())
    }

    fn disturbed_outcome() -> StartupLabOutcome {
        let sample = LaunchSample {
            wall_ns: 240_000_000,
            internal_ns: None,
            surface: Surface::Headless,
            steal_ticks: Some(100),
            steal_fraction: Some(0.9),
            run_delay_ns: Some(0),
        };
        StartupLabOutcome {
            cold: None,
            cold_unavailable: Some("no drop_caches".to_owned()),
            warm: StartupRun {
                mode: PageCacheMode::Warm,
                requested: STARTUP_MIN_LAUNCHES,
                samples: vec![sample; STARTUP_MIN_LAUNCHES],
                host_probes: vec![Some(0.9); STARTUP_MIN_LAUNCHES + 1],
            },
            control: None,
            launches: STARTUP_MIN_LAUNCHES,
        }
    }

    fn inputs(browser_labs_skipped: bool, startup: Option<StartupLabOutcome>) -> LabInputs {
        LabInputs {
            browser_labs_skipped,
            startup,
            startup_unavailable: None,
            spare: None,
            memory: None,
            memory_unavailable: None,
            frames: Vec::new(),
            energy: Vec::new(),
            host: probe_host(),
        }
    }

    fn verdict(red: bool) -> MemoryGateVerdict {
        MemoryGateVerdict {
            aux_marginal_per_tab: 1,
            chrome_marginal_per_tab: None,
            within_budget: !red,
            within_ratio: None,
            red,
        }
    }

    fn memory_outcome(verdict: Result<MemoryGateVerdict, String>) -> MemoryLabOutcome {
        MemoryLabOutcome {
            aux_rows: Vec::new(),
            clean: None,
            chrome_rows: None,
            chrome_flags: Vec::new(),
            chrome_version: None,
            chrome_sha256: None,
            verdict,
            leaked: false,
        }
    }

    #[test]
    fn the_leak_control_needs_the_leak_to_turn_the_gate_red() {
        let run = |clean: Result<MemoryGateVerdict, String>, leaked| {
            let mut outcome = memory_outcome(leaked);
            outcome.clean = Some(CleanRun {
                rows: Vec::new(),
                verdict: clean,
            });
            check_leak_control(&outcome)
        };
        assert!(run(Ok(verdict(false)), Ok(verdict(true))).is_ok());
        assert!(run(Ok(verdict(false)), Ok(verdict(false))).is_err());
        // Over budget without the leak, or unable to finish: nothing shown.
        assert!(run(Ok(verdict(true)), Ok(verdict(true))).is_err());
        assert!(run(Err("at 10 tabs".to_owned()), Ok(verdict(true))).is_err());
        assert!(run(Ok(verdict(false)), Err("at 10 tabs".to_owned())).is_err());
        assert!(check_leak_control(&memory_outcome(Ok(verdict(true)))).is_err());
    }

    /// One control failing must not hide what the other showed.
    #[test]
    fn both_negative_controls_are_judged() {
        let mut broken = inputs(false, Some(disturbed_outcome()));
        let mut outcome = memory_outcome(Err("at 10 tabs".to_owned()));
        outcome.clean = Some(CleanRun {
            rows: Vec::new(),
            verdict: Err("at 10 tabs".to_owned()),
        });
        broken.memory = Some(outcome);
        let message = check_negative_controls(&broken).err().unwrap_or_default();
        assert!(message.contains("at 10 tabs"), "{message}");
        assert!(message.contains("delayed-page"), "{message}");
    }

    #[test]
    fn report_and_receipt_name_the_memory_workarounds() -> Result<(), String> {
        let mut measured = inputs(false, None);
        assert_eq!(selection_label(&measured), None);
        measured.memory = Some(memory_outcome(Ok(verdict(false))));
        let label = selection_label(&measured).ok_or("no receipt label")?;
        let report = to_json_string_pretty(&memory_lab_json(&measured));
        assert_eq!(LAB_TABS_PER_PARTITION, 12);
        for workaround in MEMORY_LAB_WORKAROUNDS {
            assert!(label.contains(workaround), "{label}");
            assert!(report.contains(workaround), "{report}");
        }
        assert!(report.contains("\"tabs_per_partition\": 12"), "{report}");
        Ok(())
    }

    /// A browser that dies under the workload is a failed gate in a written
    /// report, never a run that leaves no report behind.
    #[test]
    fn a_browser_that_dies_in_the_memory_lab_fails_the_gate() -> Result<(), String> {
        let args = [
            "perf_lab",
            "--out",
            "o.json",
            "--shell-bin",
            "/bin/false",
            "--renderer-bin",
            "/bin/false",
        ]
        .map(str::to_owned);
        let mut failed = inputs(false, None);
        failed.memory = run_memory_lab(&parse_args(&args)?)?.0;
        let gates = evaluate_gates(&failed);
        let budget = gates
            .iter()
            .find(|gate| gate.name == "memory_pss_per_tab_budget")
            .ok_or("no budget gate")?;
        let GateState::Fail(detail) = &budget.state else {
            return Err("the budget gate is not red".to_owned());
        };
        assert!(detail.contains("at 1 tabs"), "{detail}");
        Ok(())
    }

    #[test]
    fn a_gate_that_could_not_measure_blocks_enforcement() -> Result<(), String> {
        let outcome = disturbed_outcome();
        assert!(startup_gate_state(&outcome, Some(&outcome.warm), None).blocks());
        assert!(startup_gate_state(&outcome, None, Some("no drop_caches")).blocks());

        let args = ["perf_lab", "--out", "o.json", "--enforce"].map(str::to_owned);
        let parsed = parse_args(&args)?;
        // Browser binaries missing: nothing was measured, so nothing passed.
        let unmeasured = inputs(false, None);
        let message = finish(&parsed, &unmeasured, &evaluate_gates(&unmeasured))
            .err()
            .ok_or("enforcement exited clean without measuring")?;
        for name in [
            "startup_cold_p50_lt_150ms (unmeasured)",
            "startup_warm_p50_lt_150ms (unmeasured)",
            "spare_assign_lt_5ms (unmeasured)",
            "memory_pss_per_tab_budget (unmeasured)",
            "memory_pss_le_70pct_chrome (unmeasured)",
        ] {
            assert!(message.contains(name), "{message}");
        }
        // Switching the browser labs off is the operator's choice.
        let skipped = inputs(true, None);
        let message = finish(&parsed, &skipped, &evaluate_gates(&skipped))
            .err()
            .ok_or("a missing renderer must still block")?;
        assert_eq!(
            message,
            "lab gates blocked: spare_assign_lt_5ms (unmeasured)"
        );
        Ok(())
    }
}
