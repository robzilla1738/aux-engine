#![forbid(unsafe_code)]

//! Deterministic 300-page replay runner (Aux Engine side) and local replay
//! server for the Chrome comparison harness.
//!
//! Usage:
//! `replay_bench --corpus <300-pages.tsv> --base-url <url> --out <aux.json>`
//! `             [--trace-dir <dir>] [--width 1280] [--height 800]`
//! `replay_bench --corpus <300-pages.tsv> --serve --port-file <path>`
//!
//! The measure mode renders every corpus page through the release
//! `render_url` pipeline against the local deterministic replay server and
//! records per-page first paint, LCP, load time, phase timings, and optional
//! per-page JSON trace receipts. Any failed page stays in the 300-page
//! denominator and exits nonzero after the report is written.
//!
//! Spec: Aux Engine SPEC §1 (page load/LCP/memory), §23 (performance lab),
//! §24 (differential oracles).

use std::env;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ae_base::phase_trace::Phase;
use ae_shell_headless::render::{RenderOptions, render_url};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, sha256_file, write_receipt_for_report,
};
use ae_testing::replay::{ReplayCorpus, ReplayServer};

const AUX_REPORT_SCHEMA: &str = "aux-engine/replay-aux/1";

struct Args {
    corpus: PathBuf,
    base_url: Option<String>,
    out: Option<PathBuf>,
    trace_dir: Option<PathBuf>,
    width: f64,
    height: f64,
    serve: bool,
    port_file: Option<PathBuf>,
}

fn main() {
    if let Err(message) = run() {
        let _ = writeln!(std::io::stderr().lock(), "replay_bench: {message}");
        std::process::exit(1);
    }
}

fn parse_args() -> Result<Args, String> {
    let mut corpus = None;
    let mut base_url = None;
    let mut out = None;
    let mut trace_dir = None;
    let mut width = 1280.0;
    let mut height = 800.0;
    let mut serve = false;
    let mut port_file = None;
    let args: Vec<String> = env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = |index: usize| -> Result<&String, String> {
            args.get(index)
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--corpus" => {
                index += 1;
                corpus = Some(PathBuf::from(value(index)?));
            }
            "--base-url" => {
                index += 1;
                base_url = Some(value(index)?.clone());
            }
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(value(index)?));
            }
            "--trace-dir" => {
                index += 1;
                trace_dir = Some(PathBuf::from(value(index)?));
            }
            "--port-file" => {
                index += 1;
                port_file = Some(PathBuf::from(value(index)?));
            }
            "--width" => {
                index += 1;
                width = value(index)?
                    .parse::<f64>()
                    .map_err(|_| "--width must be a number".to_owned())?;
            }
            "--height" => {
                index += 1;
                height = value(index)?
                    .parse::<f64>()
                    .map_err(|_| "--height must be a number".to_owned())?;
            }
            "--serve" => serve = true,
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    if !width.is_finite() || width <= 0.0 || !height.is_finite() || height <= 0.0 {
        return Err("viewport width and height must be positive finite numbers".to_owned());
    }
    Ok(Args {
        corpus: corpus.ok_or("missing --corpus")?,
        base_url,
        out,
        trace_dir,
        width,
        height,
        serve,
        port_file,
    })
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let corpus = ReplayCorpus::from_path(&args.corpus)?;
    if args.serve {
        return serve(&corpus, args.port_file.as_deref());
    }
    let base_url = args.base_url.ok_or("missing --base-url")?;
    let out = args.out.ok_or("missing --out")?;
    measure(
        &corpus,
        &args.corpus,
        &base_url,
        &out,
        args.trace_dir.as_deref(),
        args.width,
        args.height,
    )
}

fn serve(corpus: &ReplayCorpus, port_file: Option<&Path>) -> Result<(), String> {
    let server = ReplayServer::start(corpus).map_err(|error| error.to_string())?;
    let base_url = server.base_url();
    if let Some(path) = port_file {
        std::fs::write(path, format!("{base_url}\n"))
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    } else {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{base_url}");
        let _ = stdout.flush();
    }
    // Hold the server until the orchestrator closes stdin or kills the process.
    let mut buffer = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut buffer);
    Ok(())
}

struct PageResult {
    url: String,
    ok: bool,
    error: Option<String>,
    wall_ns: u64,
    total_ns: Option<u64>,
    first_paint_ns: Option<u64>,
    load_ns: Option<u64>,
    lcp_ns: Option<u64>,
    lcp_area_px2: Option<u64>,
    phases: Vec<(Phase, u64)>,
    trace_path: Option<String>,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn measure(
    corpus: &ReplayCorpus,
    corpus_path: &Path,
    base_url: &str,
    out: &Path,
    trace_dir: Option<&Path>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let git_state =
        probe_git(Path::new(".")).map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let corpus_digest = sha256_file(corpus_path).ok();
    if let Some(dir) = trace_dir {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }
    let mut options = RenderOptions::new(width);
    options.viewport_height = height;
    let base = base_url.trim_end_matches('/');
    let mut results = Vec::with_capacity(corpus.pages.len());
    let mut succeeded = 0usize;
    for (index, page_path) in corpus.pages.iter().enumerate() {
        let url = format!("{base}{page_path}");
        let started = Instant::now();
        let rendered = render_url(&url, &options);
        let wall_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        match rendered {
            Ok(page) => {
                let trace = &page.phase_trace;
                let mut trace_path = None;
                if let Some(dir) = trace_dir {
                    let safe = page_path
                        .trim_start_matches('/')
                        .chars()
                        .map(|character| {
                            if character.is_ascii_alphanumeric() || character == '-' {
                                character
                            } else {
                                '_'
                            }
                        })
                        .collect::<String>();
                    let path = dir.join(format!("{index:03}-{safe}.trace.json"));
                    std::fs::write(&path, trace.to_json())
                        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
                    trace_path = Some(path.to_string_lossy().into_owned());
                }
                results.push(PageResult {
                    url,
                    ok: true,
                    error: None,
                    wall_ns,
                    total_ns: Some(trace.total_ns),
                    first_paint_ns: trace.first_paint_ns(),
                    load_ns: trace.load_ns(),
                    lcp_ns: trace.lcp_ns(),
                    lcp_area_px2: trace.lcp_area_px2,
                    phases: Phase::ALL
                        .iter()
                        .map(|phase| (*phase, trace.phase_total_ns(*phase)))
                        .collect(),
                    trace_path,
                });
                succeeded += 1;
            }
            Err(error) => {
                results.push(PageResult {
                    url,
                    ok: false,
                    error: Some(error.to_string()),
                    wall_ns,
                    total_ns: None,
                    first_paint_ns: None,
                    load_ns: None,
                    lcp_ns: None,
                    lcp_area_px2: None,
                    phases: Phase::ALL.iter().map(|phase| (*phase, 0)).collect(),
                    trace_path: None,
                });
            }
        }
    }
    let ended_at = now_rfc3339_utc();
    let report = build_report(corpus.pages.len(), succeeded, &results);
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    std::fs::write(out, &report)
        .map_err(|error| format!("cannot write {}: {error}", out.display()))?;
    let pass = u64::try_from(succeeded).unwrap_or(0);
    let fail = u64::try_from(corpus.pages.len().saturating_sub(succeeded)).unwrap_or(0);
    let counts = ReceiptCounts::from_buckets(pass, fail, 0, 0, 0, 0, 0, 0)
        .map_err(|error| error.to_string())?;
    let argv: Vec<String> = env::args().collect();
    write_receipt_for_report(
        out,
        EmitReceiptParams {
            gate: "perf/replay-aux".to_owned(),
            argv,
            started_at,
            ended_at,
            corpus: CorpusInfo {
                name: "replay-300".to_owned(),
                revision: None,
                digest: corpus_digest,
                patch_digest: None,
            },
            selection: SelectionInfo {
                kind: SelectionKind::Full,
                expression: None,
                inventory_count: Some(counts.total),
            },
            counts,
            tolerance: ae_specgen::JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: None,
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|error| error.to_string())?;
    if succeeded != corpus.pages.len() {
        return Err(format!(
            "{} of {} pages failed; report written to {}",
            corpus.pages.len() - succeeded,
            corpus.pages.len(),
            out.display()
        ));
    }
    Ok(())
}

fn build_report(page_count: usize, succeeded: usize, pages: &[PageResult]) -> String {
    let mut out = String::from("{\n");
    let _ = writeln!(out, "  \"schema\": \"{AUX_REPORT_SCHEMA}\",");
    let _ = writeln!(out, "  \"pages_total\": {page_count},");
    let _ = writeln!(out, "  \"pages_succeeded\": {succeeded},");
    let _ = writeln!(
        out,
        "  \"pages_failed\": {},",
        page_count.saturating_sub(succeeded)
    );
    out.push_str("  \"pages\": [\n");
    for (index, page) in pages.iter().enumerate() {
        out.push_str("    {");
        let _ = write!(out, "\"url\":{}", json_string(&page.url));
        let _ = write!(out, ",\"ok\":{}", page.ok);
        let _ = write!(out, ",\"wall_ns\":{}", page.wall_ns);
        push_opt_u64(&mut out, "total_ns", page.total_ns);
        push_opt_u64(&mut out, "first_paint_ns", page.first_paint_ns);
        push_opt_u64(&mut out, "load_ns", page.load_ns);
        push_opt_u64(&mut out, "lcp_ns", page.lcp_ns);
        push_opt_u64(&mut out, "lcp_area_px2", page.lcp_area_px2);
        if let Some(error) = &page.error {
            let _ = write!(out, ",\"error\":{}", json_string(error));
        }
        if let Some(trace_path) = &page.trace_path {
            let _ = write!(out, ",\"trace_path\":{}", json_string(trace_path));
        }
        out.push_str(",\"phases_ns\":{");
        for (phase_index, (phase, nanos)) in page.phases.iter().enumerate() {
            if phase_index > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{}\":{nanos}", phase.name());
        }
        out.push_str("}}");
        if index + 1 < pages.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

fn push_opt_u64(out: &mut String, name: &str, value: Option<u64>) {
    let _ = write!(out, ",\"{name}\":");
    match value {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            character => out.push(character),
        }
    }
    out.push('"');
    out
}
