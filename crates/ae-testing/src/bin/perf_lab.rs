#![forbid(unsafe_code)]

//! Pinned-lab runner: one deterministic pass over every perf-lab proxy with
//! budget gates, writing a single evidence document.
//!
//! Spec: Aux Engine SPEC §1 and §23. See `docs/perf-lab.md` for the pinned
//! hardware, corpora, noise bands, and anti-gaming rules behind this binary.
//!
//! Usage:
//! `perf_lab --out <json> [--enforce] [--iterations N] [--warmup N]`
//! `         [--aux-rss-mb <f> --reference-rss-mb <f>]`
//!
//! `--enforce` exits nonzero when any measured gate fails. The spare gate is
//! evaluated only when the `ae-renderer` binary is present; otherwise it is
//! recorded as skipped. The memory-ratio gate is evaluated only when both RSS
//! figures are supplied from lab host tooling; otherwise it is pending.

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
    MEMORY_TAB_COUNTS, TabMemorySample, check_memory_ratio, run_memory_corpus,
};
use ae_testing::perf::{PerfReport, PerfRunOptions, local_workload, run_workload};
use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
};
use ae_testing::startup::{
    COLD_START_BUDGET_NS, ColdStartSample, SPARE_ASSIGN_BUDGET_NS, SpareAssignSample,
    check_cold_start, check_spare_assign, locate_renderer_binary, sample_cold_start,
    sample_spare_assign,
};

/// Stable schema identifier of the lab evidence document.
const LAB_SCHEMA: &str = "aux-engine-perf-lab/1";

struct LabArgs {
    out: PathBuf,
    enforce: bool,
    options: PerfRunOptions,
    aux_rss_mb: Option<f64>,
    reference_rss_mb: Option<f64>,
}

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "perf-lab: {message}");
        std::process::exit(1);
    }
}

fn parse_args(args: &[String]) -> Result<LabArgs, String> {
    let mut out = None;
    let mut enforce = false;
    let mut iterations = PerfRunOptions::default().iterations;
    let mut warmup = PerfRunOptions::default().warmup;
    let mut aux_rss_mb = None;
    let mut reference_rss_mb = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(args.get(index).ok_or("missing --out value")?));
            }
            "--enforce" => {
                enforce = true;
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
            "--aux-rss-mb" => {
                index += 1;
                aux_rss_mb = Some(parse_metric(
                    args.get(index).ok_or("missing --aux-rss-mb value")?,
                    "--aux-rss-mb",
                )?);
            }
            "--reference-rss-mb" => {
                index += 1;
                reference_rss_mb = Some(parse_metric(
                    args.get(index).ok_or("missing --reference-rss-mb value")?,
                    "--reference-rss-mb",
                )?);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(LabArgs {
        out: out.ok_or("missing --out")?,
        enforce,
        options: PerfRunOptions { iterations, warmup },
        aux_rss_mb,
        reference_rss_mb,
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

fn parse_metric(value: &str, flag: &str) -> Result<f64, String> {
    let metric: f64 = value
        .parse()
        .map_err(|_| format!("{flag} must be a number"))?;
    if !metric.is_finite() || metric < 0.0 {
        return Err(format!("{flag} must be a finite non-negative number"));
    }
    Ok(metric)
}

struct Gate {
    name: &'static str,
    state: GateState,
}

enum GateState {
    Pass,
    Fail(String),
    Skipped(String),
    Pending(String),
}

impl GateState {
    fn json(&self) -> JsonValue {
        match self {
            Self::Pass => JsonValue::String("pass".to_owned()),
            Self::Fail(detail) => JsonValue::Object(BTreeMap::from([
                ("result".to_owned(), JsonValue::String("fail".to_owned())),
                ("detail".to_owned(), JsonValue::String(detail.clone())),
            ])),
            Self::Skipped(detail) => JsonValue::Object(BTreeMap::from([
                ("result".to_owned(), JsonValue::String("skipped".to_owned())),
                ("detail".to_owned(), JsonValue::String(detail.clone())),
            ])),
            Self::Pending(detail) => JsonValue::Object(BTreeMap::from([
                (
                    "result".to_owned(),
                    JsonValue::String("pending_lab".to_owned()),
                ),
                ("detail".to_owned(), JsonValue::String(detail.clone())),
            ])),
        }
    }

    const fn blocks(&self) -> bool {
        matches!(self, Self::Fail(_))
    }
}

struct LabInputs {
    cold: ColdStartSample,
    spare: Option<SpareAssignSample>,
    memory: Vec<TabMemorySample>,
    frames: Vec<FrameTrace>,
    energy: Vec<EnergySample>,
}

fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();

    let workload = local_workload();
    let report = run_workload(&workload, parsed.options).map_err(|error| error.to_string())?;
    let cold = sample_cold_start().map_err(|error| error.to_string())?;
    let spare = match locate_renderer_binary() {
        Ok(binary) => Some(sample_spare_assign(&binary).map_err(|error| error.to_string())?),
        Err(_) => None,
    };
    let memory = run_memory_corpus(&MEMORY_TAB_COUNTS).map_err(|error| error.to_string())?;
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
        cold,
        spare,
        memory,
        frames,
        energy,
    };

    let gates = evaluate_gates(&inputs, parsed.aux_rss_mb, parsed.reference_rss_mb);
    let ended_at = now_rfc3339_utc();
    let document = lab_json(&parsed, &report, &inputs, &gates);
    write_json(&parsed.out, &document)?;
    let (mut pass, mut fail, mut skip, mut unrun) = (0_u64, 0_u64, 0_u64, 0_u64);
    for gate in &gates {
        match gate.state {
            GateState::Pass => pass += 1,
            GateState::Fail(_) => fail += 1,
            GateState::Skipped(_) => skip += 1,
            GateState::Pending(_) => unrun += 1,
        }
    }
    let counts = ReceiptCounts::from_buckets(pass, fail, 0, 0, 0, skip, unrun, 0)
        .map_err(|error| error.to_string())?;
    write_receipt_for_report(
        &parsed.out,
        EmitReceiptParams {
            gate: "perf-lab/local".to_owned(),
            argv: args,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("perf-lab-local"),
            selection: SelectionInfo {
                kind: SelectionKind::Full,
                expression: None,
                inventory_count: Some(counts.total),
            },
            counts,
            tolerance: JsonValue::Null,
            timeout_ms: None,
            process_model: "mixed".to_owned(),
            reference: None,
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
    .map_err(|error| error.to_string())?;
    print_summary(&report, &inputs, &gates);

    if parsed.enforce {
        let blocked: Vec<&Gate> = gates.iter().filter(|gate| gate.state.blocks()).collect();
        if !blocked.is_empty() {
            let names: Vec<&str> = blocked.iter().map(|gate| gate.name).collect();
            return Err(format!("lab gates blocked: {}", names.join(", ")));
        }
    }
    Ok(())
}

fn evaluate_gates(
    inputs: &LabInputs,
    aux_rss_mb: Option<f64>,
    reference_rss_mb: Option<f64>,
) -> Vec<Gate> {
    let mut gates = Vec::new();
    gates.push(Gate {
        name: "cold_start_lt_150ms",
        state: if check_cold_start(&inputs.cold) {
            GateState::Pass
        } else {
            GateState::Fail(format!("{}ns exceeds 150ms", inputs.cold.total_ns))
        },
    });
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
            state: GateState::Skipped("ae-renderer binary not built".to_owned()),
        },
    });
    gates.push(Gate {
        name: "memory_linear_scaling",
        state: if memory_scales_linearly(&inputs.memory) {
            GateState::Pass
        } else {
            GateState::Fail("per-tab bytes diverge across 10/50/200 rows".to_owned())
        },
    });
    gates.push(match (aux_rss_mb, reference_rss_mb) {
        (Some(aux), Some(reference)) => Gate {
            name: "memory_rss_le_70pct",
            state: if check_memory_ratio(aux, reference) {
                GateState::Pass
            } else {
                GateState::Fail(format!("{aux}MiB exceeds 70% of {reference}MiB"))
            },
        },
        _ => Gate {
            name: "memory_rss_le_70pct",
            state: GateState::Pending(
                "needs pinned-lab RSS for aux and reference on the same host".to_owned(),
            ),
        },
    });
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

fn memory_scales_linearly(memory: &[TabMemorySample]) -> bool {
    if memory.is_empty() {
        return false;
    }
    let mut floor = u64::MAX;
    let mut ceiling = 0_u64;
    for row in memory {
        if row.bytes_per_tab == 0 {
            return false;
        }
        floor = floor.min(row.bytes_per_tab);
        ceiling = ceiling.max(row.bytes_per_tab);
    }
    if floor == 0 {
        return false;
    }
    let Some(scaled) = floor.checked_mul(105) else {
        return false;
    };
    ceiling.checked_mul(100).is_some_and(|top| top <= scaled)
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
        ])),
    );
    root.insert("workload".to_owned(), workload_json(report));
    root.insert(
        "cold_start".to_owned(),
        JsonValue::Object(BTreeMap::from([
            ("boot_ns".to_owned(), number_u64(inputs.cold.boot_ns)),
            (
                "first_eval_ns".to_owned(),
                number_u64(inputs.cold.first_eval_ns),
            ),
            (
                "first_paint_ns".to_owned(),
                number_u64(inputs.cold.first_paint_ns),
            ),
            ("total_ns".to_owned(), number_u64(inputs.cold.total_ns)),
            ("budget_ns".to_owned(), number_u64(COLD_START_BUDGET_NS)),
            (
                "pass".to_owned(),
                JsonValue::Bool(check_cold_start(&inputs.cold)),
            ),
        ])),
    );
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
    root.insert(
        "memory".to_owned(),
        JsonValue::Array(inputs.memory.iter().map(memory_json).collect()),
    );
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
    root.insert("enforce".to_owned(), JsonValue::Bool(parsed.enforce));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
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

fn memory_json(row: &TabMemorySample) -> JsonValue {
    JsonValue::Object(BTreeMap::from([
        ("tabs".to_owned(), usize_number(row.tabs)),
        ("html_bytes".to_owned(), number_u64(row.html_bytes)),
        ("bytes_per_tab".to_owned(), number_u64(row.bytes_per_tab)),
        (
            "rss_pages_before".to_owned(),
            row.rss_pages_before.map_or(JsonValue::Null, number_u64),
        ),
        (
            "rss_pages_after".to_owned(),
            row.rss_pages_after.map_or(JsonValue::Null, number_u64),
        ),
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
    let _ = writeln!(
        stdout,
        "perf-lab: cold start {} (budget 150ms)",
        micros(u64_to_ms(inputs.cold.total_ns))
    );
    match &inputs.spare {
        Some(sample) => {
            let _ = writeln!(
                stdout,
                "perf-lab: spare assign {} (spawn {} reported, budget 5ms)",
                micros(u64_to_ms(sample.assign_ns)),
                micros(u64_to_ms(sample.spawn_ns))
            );
        }
        None => {
            let _ = writeln!(
                stdout,
                "perf-lab: spare assign skipped (no ae-renderer binary)"
            );
        }
    }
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
            GateState::Skipped(detail) => format!("skipped ({detail})"),
            GateState::Pending(detail) => format!("pending lab ({detail})"),
        };
        let _ = writeln!(stdout, "perf-lab: gate {}: {state}", gate.name);
    }
}

#[allow(clippy::cast_precision_loss)]
fn u64_to_ms(value: u64) -> f64 {
    value as f64
}

fn micros(nanoseconds: f64) -> String {
    format!("{:.1}us", nanoseconds / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn memory_scales_linearly_for_even_rows() {
        let rows = [
            TabMemorySample {
                tabs: 10,
                html_bytes: 10_000,
                bytes_per_tab: 1000,
                rss_pages_before: None,
                rss_pages_after: None,
            },
            TabMemorySample {
                tabs: 50,
                html_bytes: 51_000,
                bytes_per_tab: 1020,
                rss_pages_before: None,
                rss_pages_after: None,
            },
        ];
        assert!(memory_scales_linearly(&rows));
        assert!(!memory_scales_linearly(&[]));
    }
}
