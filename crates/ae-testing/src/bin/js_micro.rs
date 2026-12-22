#![forbid(unsafe_code)]

//! Permanent JavaScript micro-benchmark suite with scaling checks (`JS-00`).
//!
//! Loads workloads strictly from a suite manifest directory (default
//! `tools/perf/js-micro`), runs every workload at `n`, `2n`, and `4n` in Aux's
//! default tier (`ae_js_vm::Realm`) and in pinned Chrome for Testing both with
//! default flags (JIT on) and with `--js-flags=--jitless`, emits a JSON
//! receipt (`aux-engine-js-micro/1`, aligned with `aux-engine/receipt/2`
//! metadata fields) and prints one summary table.
//!
//! A linear workload fails when doubling `n` costs more than `scalingLimit`
//! (default `2.5x`) on Aux, when Aux errors, or when checksums disagree across
//! engines. The receipt and summary table are emitted before exiting nonzero.
//!
//! Usage:
//! `js_micro [--suite-dir <path>] [--out <json>] [--iterations N] [--warmup N]`
//! `         [--chrome <path>] [--no-chrome]`

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ae_js_vm::Realm;
use ae_specgen::json::{JsonValue, parse_json, to_json_string_pretty};
use ae_specgen::sha256::sha256_hex;
use ae_testing::perf::median;

const SCHEMA: &str = "aux-engine-js-micro/1";
const GATE: &str = "js-micro";
const DEFAULT_SUITE_DIR: &str = "tools/perf/js-micro";
const DEFAULT_ITERATIONS: usize = 5;
const DEFAULT_WARMUP: usize = 1;
const DEFAULT_SCALING_LIMIT: f64 = 2.5;
const SIZE_MULTIPLIERS: [u64; 3] = [1, 2, 4];
const RESULT_PRE_OPEN: &str = "<pre id=\"js-micro-result\">";
const RESULT_PRE_CLOSE: &str = "</pre>";
const METHOD: &str = "Aux runs each workload in a fresh ae_js_vm::Realm (parse/load untimed, Instant around bench(sz)). Chrome runs all workloads in one headless fresh-profile page per mode (default JIT and --js-flags=--jitless) using performance.now() after warmup.";

struct Args {
    suite_dir: PathBuf,
    out: Option<PathBuf>,
    iterations: usize,
    warmup: usize,
    chrome_override: Option<PathBuf>,
    run_chrome: bool,
}

struct WorkloadSpec {
    name: String,
    category: String,
    file: String,
    source: String,
    base_n: u64,
    expected_complexity: String,
    scaling_limit: f64,
}

struct Manifest {
    default_scaling_limit: f64,
    workloads: Vec<WorkloadSpec>,
}

#[derive(Clone)]
struct TimingStats {
    samples: Vec<f64>,
    median: f64,
    mad: f64,
}

#[derive(Clone)]
struct EngineSample {
    stats: TimingStats,
    checksum: Option<f64>,
}

struct ChromeBinary {
    path: PathBuf,
    version: String,
    sha256: String,
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path)
            .map_err(|err| format!("create temp dir {}: {err}", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SizeResult {
    n: u64,
    aux: Option<EngineSample>,
    aux_error: Option<String>,
    chrome_jit: Option<EngineSample>,
    chrome_jitless: Option<EngineSample>,
    checksum_mismatch: Option<String>,
}

struct RowResult {
    spec: WorkloadSpec,
    sizes: Vec<SizeResult>,
    aux_ratio_2n_over_n: Option<f64>,
    aux_ratio_4n_over_2n: Option<f64>,
    max_aux_ratio: Option<f64>,
    chrome_jit_max_ratio: Option<f64>,
    chrome_jitless_max_ratio: Option<f64>,
    status: &'static str,
    reason: Option<String>,
}

struct HostInfo {
    cpu: String,
    os: String,
    arch: String,
    kernel: Option<String>,
    ram_bytes: Option<u64>,
    load_avg: Option<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(passed) => {
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            let _ = writeln!(std::io::stderr().lock(), "js-micro: {message}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args(raw_args: &[String]) -> Result<Args, String> {
    let mut suite_dir = PathBuf::from(DEFAULT_SUITE_DIR);
    let mut out = None;
    let mut iterations = DEFAULT_ITERATIONS;
    let mut warmup = DEFAULT_WARMUP;
    let mut chrome_override = None;
    let mut run_chrome = true;
    let mut index = 1;
    while index < raw_args.len() {
        match raw_args[index].as_str() {
            "--suite-dir" => {
                index += 1;
                suite_dir = PathBuf::from(raw_args.get(index).ok_or("missing --suite-dir value")?);
            }
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(
                    raw_args.get(index).ok_or("missing --out value")?,
                ));
            }
            "--iterations" => {
                index += 1;
                iterations = raw_args
                    .get(index)
                    .ok_or("missing --iterations value")?
                    .parse::<usize>()
                    .map_err(|_| "invalid --iterations value")?;
                if iterations == 0 {
                    return Err("--iterations must be >= 1".to_owned());
                }
            }
            "--warmup" => {
                index += 1;
                warmup = raw_args
                    .get(index)
                    .ok_or("missing --warmup value")?
                    .parse::<usize>()
                    .map_err(|_| "invalid --warmup value")?;
            }
            "--chrome" => {
                index += 1;
                chrome_override = Some(PathBuf::from(
                    raw_args.get(index).ok_or("missing --chrome value")?,
                ));
            }
            "--no-chrome" => {
                run_chrome = false;
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(Args {
        suite_dir,
        out,
        iterations,
        warmup,
        chrome_override,
        run_chrome,
    })
}

fn run() -> Result<bool, String> {
    let raw_args: Vec<String> = env::args().collect();
    let args = parse_args(&raw_args)?;
    let manifest = load_manifest(&args.suite_dir)?;
    let started_at = utc_timestamp_now();

    let chrome = if args.run_chrome {
        Some(resolve_chrome(args.chrome_override.as_deref())?)
    } else {
        None
    };

    let chrome_jit = if let Some(bin) = chrome.as_ref() {
        Some(run_chrome_suite(
            bin,
            &manifest,
            args.iterations,
            args.warmup,
            false,
        )?)
    } else {
        None
    };
    let chrome_jitless = if let Some(bin) = chrome.as_ref() {
        Some(run_chrome_suite(
            bin,
            &manifest,
            args.iterations,
            args.warmup,
            true,
        )?)
    } else {
        None
    };

    let mut rows = Vec::with_capacity(manifest.workloads.len());
    for spec in manifest.workloads {
        rows.push(run_workload_row(
            spec,
            args.iterations,
            args.warmup,
            chrome_jit.as_ref(),
            chrome_jitless.as_ref(),
        ));
    }

    let ended_at = utc_timestamp_now();
    let all_passed = rows.iter().all(|row| row.status == "pass");
    let receipt = build_receipt(
        &raw_args,
        &args,
        manifest.default_scaling_limit,
        &started_at,
        &ended_at,
        chrome.as_ref(),
        chrome_jit.as_ref().map(|run| run.flags.as_slice()),
        chrome_jitless.as_ref().map(|run| run.flags.as_slice()),
        &rows,
    );

    if let Some(out_path) = &args.out {
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create output dir {}: {err}", parent.display()))?;
        }
        let encoded = format!("{}\n", to_json_string_pretty(&receipt));
        fs::write(out_path, encoded)
            .map_err(|err| format!("write receipt {}: {err}", out_path.display()))?;
    }

    let table = format_summary_table(&rows, chrome.as_ref().map(|c| c.version.as_str()));
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{table}").map_err(|err| format!("write summary table: {err}"))?;
    Ok(all_passed)
}

fn load_manifest(suite_dir: &Path) -> Result<Manifest, String> {
    let manifest_path = suite_dir.join("manifest.json");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("read manifest {}: {err}", manifest_path.display()))?;
    let root = parse_json(&text)
        .map_err(|err| format!("parse manifest {}: {err}", manifest_path.display()))?;
    let obj = as_object(&root, "manifest root")?;
    let default_scaling_limit = obj
        .get("defaultScalingLimit")
        .map_or(Ok(DEFAULT_SCALING_LIMIT), |v| {
            as_positive_f64(v, "defaultScalingLimit")
        })?;
    let items = obj
        .get("workloads")
        .and_then(JsonValue::as_array)
        .ok_or("manifest missing workloads array")?;
    if items.is_empty() {
        return Err("manifest workloads array must not be empty".to_owned());
    }
    let mut workloads = Vec::with_capacity(items.len());
    for item in items {
        let entry = as_object(item, "workload entry")?;
        let name = req_string(entry, "name")?;
        let category = req_string(entry, "category")?;
        let file = req_string(entry, "file")?;
        let base_n = req_u64(entry, "baseN")?;
        if base_n == 0 {
            return Err(format!("workload '{name}' baseN must be >= 1"));
        }
        let expected_complexity = req_string(entry, "expectedComplexity")?;
        let scaling_limit = entry
            .get("scalingLimit")
            .map_or(Ok(default_scaling_limit), |v| {
                as_positive_f64(v, "scalingLimit")
            })?;
        let script_path = suite_dir.join(&file);
        let source = fs::read_to_string(&script_path)
            .map_err(|err| format!("read workload {}: {err}", script_path.display()))?;
        workloads.push(WorkloadSpec {
            name,
            category,
            file,
            source,
            base_n,
            expected_complexity,
            scaling_limit,
        });
    }
    Ok(Manifest {
        default_scaling_limit,
        workloads,
    })
}

fn run_workload_row(
    spec: WorkloadSpec,
    iterations: usize,
    warmup: usize,
    chrome_jit: Option<&ChromeRun>,
    chrome_jitless: Option<&ChromeRun>,
) -> RowResult {
    let mut sizes = Vec::with_capacity(SIZE_MULTIPLIERS.len());
    let mut first_error = None;
    let mut first_mismatch = None;

    for mult in SIZE_MULTIPLIERS {
        let n = spec.base_n.saturating_mul(mult);
        let (aux, aux_error) = match run_aux_sample(&spec.source, n, iterations, warmup) {
            Ok(sample) => (Some(sample), None),
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err.clone());
                }
                (None, Some(err))
            }
        };
        let jit = chrome_jit.and_then(|run| run.lookup(&spec.name, n));
        let jitless = chrome_jitless.and_then(|run| run.lookup(&spec.name, n));
        let checksum_mismatch = check_checksums(
            aux.as_ref().and_then(|s| s.checksum),
            jit.and_then(|s| s.checksum),
            jitless.and_then(|s| s.checksum),
        );
        if first_mismatch.is_none() {
            first_mismatch.clone_from(&checksum_mismatch);
        }
        sizes.push(SizeResult {
            n,
            aux,
            aux_error,
            chrome_jit: jit.cloned(),
            chrome_jitless: jitless.cloned(),
            checksum_mismatch,
        });
    }

    let aux_medians: Vec<Option<f64>> = sizes
        .iter()
        .map(|s| s.aux.as_ref().map(|a| a.stats.median))
        .collect();
    let jit_medians: Vec<Option<f64>> = sizes
        .iter()
        .map(|s| s.chrome_jit.as_ref().map(|a| a.stats.median))
        .collect();
    let jitless_medians: Vec<Option<f64>> = sizes
        .iter()
        .map(|s| s.chrome_jitless.as_ref().map(|a| a.stats.median))
        .collect();

    let aux_ratio_2n_over_n = ratio_from_medians(&aux_medians, 1, 0);
    let aux_ratio_4n_over_2n = ratio_from_medians(&aux_medians, 2, 1);
    let max_aux_ratio = max_opt(aux_ratio_2n_over_n, aux_ratio_4n_over_2n);
    let chrome_jit_max_ratio = max_opt(
        ratio_from_medians(&jit_medians, 1, 0),
        ratio_from_medians(&jit_medians, 2, 1),
    );
    let chrome_jitless_max_ratio = max_opt(
        ratio_from_medians(&jitless_medians, 1, 0),
        ratio_from_medians(&jitless_medians, 2, 1),
    );

    let (status, reason) = evaluate_row_status(
        first_error,
        first_mismatch,
        &spec.expected_complexity,
        spec.scaling_limit,
        max_aux_ratio,
    );

    RowResult {
        spec,
        sizes,
        aux_ratio_2n_over_n,
        aux_ratio_4n_over_2n,
        max_aux_ratio,
        chrome_jit_max_ratio,
        chrome_jitless_max_ratio,
        status,
        reason,
    }
}

fn ratio_from_medians(medians: &[Option<f64>], num_idx: usize, den_idx: usize) -> Option<f64> {
    ratio_opt(
        medians.get(num_idx).copied().flatten(),
        medians.get(den_idx).copied().flatten(),
    )
}

fn evaluate_row_status(
    first_error: Option<String>,
    first_mismatch: Option<String>,
    expected_complexity: &str,
    scaling_limit: f64,
    max_aux_ratio: Option<f64>,
) -> (&'static str, Option<String>) {
    if let Some(err) = first_error {
        return ("error", Some(err));
    }
    if let Some(mismatch) = first_mismatch {
        return ("fail", Some(mismatch));
    }
    if expected_complexity != "linear" {
        return ("pass", None);
    }
    match max_aux_ratio {
        Some(ratio) if ratio > scaling_limit => (
            "fail",
            Some(format!(
                "scaling ratio {ratio:.2}x exceeds limit {scaling_limit:.2}x"
            )),
        ),
        Some(_) => ("pass", None),
        None => (
            "fail",
            Some("could not compute scaling ratio (zero or missing median)".to_owned()),
        ),
    }
}

fn run_aux_sample(
    source: &str,
    n: u64,
    iterations: usize,
    warmup: usize,
) -> Result<EngineSample, String> {
    let call = format!("bench({n})");
    let mut checksum = None;
    for _ in 0..warmup {
        let mut realm = Realm::new().map_err(|err| format!("realm boot: {err}"))?;
        realm
            .eval(source)
            .map_err(|err| format!("eval workload: {err}"))?;
        let outcome = realm
            .eval(&call)
            .map_err(|err| format!("eval {call}: {err}"))?;
        let value = parse_checksum(&outcome.value)?;
        checksum = Some(value);
    }

    let mut samples_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let mut realm = Realm::new().map_err(|err| format!("realm boot: {err}"))?;
        realm
            .eval(source)
            .map_err(|err| format!("eval workload: {err}"))?;
        let start = Instant::now();
        let outcome = realm
            .eval(&call)
            .map_err(|err| format!("eval {call}: {err}"))?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        let value = parse_checksum(&outcome.value)?;
        if let Some(prev) = checksum {
            if !checksums_match(prev, value) {
                return Err(format!("non-deterministic Aux checksum: {prev} vs {value}"));
            }
        } else {
            checksum = Some(value);
        }
        samples_ms.push(elapsed_ms);
    }
    Ok(EngineSample {
        stats: compute_stats(samples_ms)?,
        checksum,
    })
}

struct ChromeRun {
    flags: Vec<String>,
    results: BTreeMap<(String, u64), EngineSample>,
}

impl ChromeRun {
    fn lookup(&self, name: &str, n: u64) -> Option<&EngineSample> {
        self.results.get(&(name.to_owned(), n))
    }
}

fn run_chrome_suite(
    chrome: &ChromeBinary,
    manifest: &Manifest,
    iterations: usize,
    warmup: usize,
    jitless: bool,
) -> Result<ChromeRun, String> {
    let temp = TempDir::create(if jitless {
        "aux-js-micro-jitless"
    } else {
        "aux-js-micro-jit"
    })?;
    let profile_dir = temp.path().join("profile");
    fs::create_dir_all(&profile_dir).map_err(|err| format!("create chrome profile: {err}"))?;
    let html_path = temp.path().join("runner.html");
    let html = build_chrome_html(manifest, iterations, warmup);
    fs::write(&html_path, html).map_err(|err| format!("write chrome runner html: {err}"))?;

    let mut flags = vec![
        "--headless=new".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
    ];
    if jitless {
        flags.push("--js-flags=--jitless".to_owned());
    }
    flags.push("--dump-dom".to_owned());
    let file_url = format!("file://{}", html_path.to_string_lossy().replace(' ', "%20"));
    flags.push(file_url);

    let output = Command::new(&chrome.path)
        .args(&flags)
        .output()
        .map_err(|err| format!("spawn chrome {}: {err}", chrome.path.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "chrome exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let dom = String::from_utf8_lossy(&output.stdout);
    let payload = extract_pre_json(&dom)?;
    let parsed = parse_json(&payload).map_err(|err| format!("parse chrome result json: {err}"))?;
    let root = as_object(&parsed, "chrome result root")?;
    if let Some(err) = root.get("error").and_then(JsonValue::as_str) {
        return Err(format!("chrome workload error: {err}"));
    }
    let items = root
        .get("results")
        .and_then(JsonValue::as_array)
        .ok_or("chrome result missing results array")?;
    let mut results = BTreeMap::new();
    for item in items {
        let entry = as_object(item, "chrome result entry")?;
        let name = req_string(entry, "name")?;
        let n = req_u64(entry, "n")?;
        let checksum = entry.get("checksum").and_then(JsonValue::as_f64);
        let raw_samples = entry
            .get("samplesMs")
            .and_then(JsonValue::as_array)
            .ok_or("chrome entry missing samplesMs")?;
        let mut samples_ms = Vec::with_capacity(raw_samples.len());
        for value in raw_samples {
            let ms = value
                .as_f64()
                .ok_or("chrome samplesMs entry is not a number")?;
            samples_ms.push(ms);
        }
        results.insert(
            (name, n),
            EngineSample {
                stats: compute_stats(samples_ms)?,
                checksum,
            },
        );
    }
    let recorded_flags = if jitless {
        vec![
            "--headless=new".to_owned(),
            "--js-flags=--jitless".to_owned(),
        ]
    } else {
        vec!["--headless=new".to_owned()]
    };
    Ok(ChromeRun {
        flags: recorded_flags,
        results,
    })
}

fn build_chrome_html(manifest: &Manifest, iterations: usize, warmup: usize) -> String {
    let mut entries = String::new();
    for (idx, spec) in manifest.workloads.iter().enumerate() {
        if idx > 0 {
            entries.push(',');
        }
        let escaped_source = spec.source.replace("</", "<\\/");
        let _ = write!(
            entries,
            "{{name:{},sizes:[{},{},{}],fn:(()=>{{{escaped_source}\nreturn bench;}})()}}",
            json_quote(&spec.name),
            spec.base_n,
            spec.base_n.saturating_mul(2),
            spec.base_n.saturating_mul(4),
        );
    }
    format!(
        "<!doctype html><html><body><pre id=\"js-micro-result\"></pre><script>\
try {{\
const workloads=[{entries}];\
const results=[];\
for (const w of workloads) {{\
  for (const n of w.sizes) {{\
    let checksum=null;\
    for (let i=0;i<{warmup};i++) checksum=w.fn(n);\
    const samplesMs=[];\
    for (let i=0;i<{iterations};i++) {{\
      const t0=performance.now();\
      const val=w.fn(n);\
      const t1=performance.now();\
      samplesMs.push(t1-t0);\
      checksum=val;\
    }}\
    results.push({{name:w.name,n:n,checksum:checksum,samplesMs:samplesMs}});\
  }}\
}}\
document.getElementById('js-micro-result').textContent=JSON.stringify({{results}});\
}} catch (e) {{\
document.getElementById('js-micro-result').textContent=JSON.stringify({{error:String(e)}});\
}}\
</script></body></html>"
    )
}

fn extract_pre_json(dom: &str) -> Result<String, String> {
    let start = dom
        .find(RESULT_PRE_OPEN)
        .ok_or("chrome output missing js-micro-result element")?
        + RESULT_PRE_OPEN.len();
    let rest = dom
        .get(start..)
        .ok_or("invalid offset in chrome dom output")?;
    let end = rest
        .find(RESULT_PRE_CLOSE)
        .ok_or("chrome output missing closing </pre>")?;
    let raw = rest
        .get(..end)
        .ok_or("invalid slice in chrome dom output")?;
    Ok(unescape_html(raw))
}

fn unescape_html(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn resolve_chrome(explicit: Option<&Path>) -> Result<ChromeBinary, String> {
    let path = if let Some(p) = explicit {
        p.to_path_buf()
    } else if let Ok(env_path) = env::var("AE_CHROME_BIN")
        && !env_path.is_empty()
    {
        PathBuf::from(env_path)
    } else {
        find_pinned_chrome()?
    };
    if !path.is_file() {
        return Err(format!("chrome binary not found at {}", path.display()));
    }
    let version_out = Command::new(&path)
        .arg("--version")
        .output()
        .map_err(|err| format!("read chrome version {}: {err}", path.display()))?;
    let version = String::from_utf8_lossy(&version_out.stdout)
        .trim()
        .to_owned();
    let bytes = fs::read(&path).map_err(|err| format!("hash chrome {}: {err}", path.display()))?;
    Ok(ChromeBinary {
        path,
        version,
        sha256: sha256_hex(&bytes),
    })
}

fn find_pinned_chrome() -> Result<PathBuf, String> {
    let pins = fs::read_to_string("corpus-pins.toml")
        .map_err(|err| format!("read corpus-pins.toml: {err}"))?;
    let version = parse_chrome_pin_version(&pins)
        .ok_or("corpus-pins.toml missing [oracle.chrome-for-testing] version")?;
    let rel = if cfg!(target_os = "macos") {
        format!(
            "oracles/chrome-for-testing/{version}/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
        )
    } else {
        format!("oracles/chrome-for-testing/{version}/chrome-linux64/chrome")
    };
    let mut roots = Vec::new();
    for var in ["AUX_CORPORA_DIR", "AUX_CORPORA_ROOT"] {
        if let Ok(val) = env::var(var)
            && !val.is_empty()
        {
            roots.push(PathBuf::from(val));
        }
    }
    roots.push(PathBuf::from(".corpora"));
    if let Some(common) = git_output(&["rev-parse", "--git-common-dir"])
        && let Some(parent) = Path::new(&common).parent()
    {
        roots.push(parent.join(".corpora"));
    }
    for root in roots {
        let candidate = root.join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "pinned chrome-for-testing {version} not found under AUX_CORPORA_DIR/AUX_CORPORA_ROOT/.corpora (pass --chrome or --no-chrome)"
    ))
}

fn parse_chrome_pin_version(pins: &str) -> Option<String> {
    let mut in_section = false;
    for line in pins.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[oracle.chrome-for-testing]";
            continue;
        }
        if in_section && let Some(rest) = trimmed.strip_prefix("version") {
            let value = rest.trim_start().strip_prefix('=')?.trim();
            return value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .map(ToOwned::to_owned);
        }
    }
    None
}

fn compute_stats(samples: Vec<f64>) -> Result<TimingStats, String> {
    let med = median(&samples).map_err(|err| format!("median: {err}"))?;
    let deviations: Vec<f64> = samples.iter().map(|sample| (sample - med).abs()).collect();
    let mad = median(&deviations).map_err(|err| format!("mad: {err}"))?;
    Ok(TimingStats {
        samples,
        median: med,
        mad,
    })
}

fn check_checksums(aux: Option<f64>, jit: Option<f64>, jitless: Option<f64>) -> Option<String> {
    let base = aux?;
    if let Some(j) = jit
        && !checksums_match(base, j)
    {
        return Some(format!("checksum mismatch: aux={base} chrome_jit={j}"));
    }
    if let Some(jl) = jitless
        && !checksums_match(base, jl)
    {
        return Some(format!("checksum mismatch: aux={base} chrome_jitless={jl}"));
    }
    None
}

fn checksums_match(a: f64, b: f64) -> bool {
    let tol = 1e-6 * a.abs().max(b.abs()).max(1.0);
    (a - b).abs() <= tol
}

fn parse_checksum(text: &str) -> Result<f64, String> {
    let value = text
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("expected numeric checksum, got '{text}'"))?;
    if !value.is_finite() {
        return Err(format!("non-finite checksum '{text}'"));
    }
    Ok(value)
}

fn ratio_opt(num: Option<f64>, den: Option<f64>) -> Option<f64> {
    let (Some(n), Some(d)) = (num, den) else {
        return None;
    };
    if d <= 0.0 || !n.is_finite() || !d.is_finite() {
        return None;
    }
    let ratio = n / d;
    ratio.is_finite().then_some(ratio)
}

fn max_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn build_receipt(
    raw_args: &[String],
    args: &Args,
    default_scaling_limit: f64,
    started_at: &str,
    ended_at: &str,
    chrome: Option<&ChromeBinary>,
    jit_flags: Option<&[String]>,
    jitless_flags: Option<&[String]>,
    rows: &[RowResult],
) -> JsonValue {
    let engine_sha = git_output(&["rev-parse", "HEAD"]);
    let tree_hash = git_output(&["rev-parse", "HEAD^{tree}"]);
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| !out.stdout.iter().all(u8::is_ascii_whitespace));
    let rustc = command_output("rustc", &["--version"]);
    let binary_sha256 = env::current_exe()
        .ok()
        .and_then(|p| fs::read(p).ok())
        .map(|b| sha256_hex(&b));
    let build_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };

    let mut selection = BTreeMap::new();
    selection.insert("kind".to_owned(), JsonValue::String("full".to_owned()));
    selection.insert("expression".to_owned(), JsonValue::Null);
    selection.insert(
        "inventoryCount".to_owned(),
        JsonValue::Number(rows.len() as f64),
    );

    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), JsonValue::String(SCHEMA.to_owned()));
    root.insert("gate".to_owned(), JsonValue::String(GATE.to_owned()));
    root.insert("engineSha".to_owned(), opt_string_json(engine_sha));
    root.insert("treeHash".to_owned(), opt_string_json(tree_hash));
    root.insert(
        "dirty".to_owned(),
        dirty.map_or(JsonValue::Null, JsonValue::Bool),
    );
    root.insert("binarySha256".to_owned(), opt_string_json(binary_sha256));
    root.insert(
        "buildProfile".to_owned(),
        JsonValue::String(build_profile.to_owned()),
    );
    root.insert("rustc".to_owned(), opt_string_json(rustc));
    root.insert(
        "rustflags".to_owned(),
        opt_string_json(env::var("RUSTFLAGS").ok()),
    );
    root.insert("argv".to_owned(), string_slice_json(raw_args));
    root.insert(
        "startedAt".to_owned(),
        JsonValue::String(started_at.to_owned()),
    );
    root.insert("endedAt".to_owned(), JsonValue::String(ended_at.to_owned()));
    root.insert(
        "processModel".to_owned(),
        JsonValue::String("in-process".to_owned()),
    );
    root.insert("method".to_owned(), JsonValue::String(METHOD.to_owned()));
    root.insert(
        "suiteDir".to_owned(),
        JsonValue::String(args.suite_dir.display().to_string()),
    );
    root.insert(
        "iterations".to_owned(),
        JsonValue::Number(args.iterations as f64),
    );
    root.insert("warmup".to_owned(), JsonValue::Number(args.warmup as f64));
    root.insert(
        "scalingLimit".to_owned(),
        finite_number_json(default_scaling_limit),
    );
    root.insert("host".to_owned(), host_to_json(&collect_host_info()));
    root.insert(
        "reference".to_owned(),
        reference_to_json(chrome, jit_flags, jitless_flags),
    );
    root.insert("selection".to_owned(), JsonValue::Object(selection));
    root.insert("counts".to_owned(), counts_to_json(rows));
    root.insert(
        "rows".to_owned(),
        JsonValue::Array(rows.iter().map(row_to_json).collect()),
    );
    JsonValue::Object(root)
}

#[allow(clippy::cast_precision_loss)]
fn counts_to_json(rows: &[RowResult]) -> JsonValue {
    let mut pass = 0usize;
    let mut fail = 0usize;
    let mut error = 0usize;
    for row in rows {
        match row.status {
            "pass" => pass += 1,
            "fail" => fail += 1,
            _ => error += 1,
        }
    }
    let total = rows.len() as f64;
    let mut counts = BTreeMap::new();
    counts.insert("total".to_owned(), JsonValue::Number(total));
    counts.insert("executed".to_owned(), JsonValue::Number(total));
    counts.insert("pass".to_owned(), JsonValue::Number(pass as f64));
    counts.insert("fail".to_owned(), JsonValue::Number(fail as f64));
    counts.insert("error".to_owned(), JsonValue::Number(error as f64));
    counts.insert("timeout".to_owned(), JsonValue::Number(0.0));
    counts.insert("crash".to_owned(), JsonValue::Number(0.0));
    counts.insert("skip".to_owned(), JsonValue::Number(0.0));
    counts.insert("unrun".to_owned(), JsonValue::Number(0.0));
    counts.insert("manual".to_owned(), JsonValue::Number(0.0));
    JsonValue::Object(counts)
}

#[allow(clippy::cast_precision_loss)]
fn host_to_json(host: &HostInfo) -> JsonValue {
    let mut host_map = BTreeMap::new();
    host_map.insert("cpu".to_owned(), JsonValue::String(host.cpu.clone()));
    host_map.insert("os".to_owned(), JsonValue::String(host.os.clone()));
    host_map.insert("arch".to_owned(), JsonValue::String(host.arch.clone()));
    host_map.insert("kernel".to_owned(), opt_string_json(host.kernel.clone()));
    host_map.insert(
        "ramBytes".to_owned(),
        host.ram_bytes
            .map_or(JsonValue::Null, |b| JsonValue::Number(b as f64)),
    );
    host_map.insert("loadAvg".to_owned(), opt_string_json(host.load_avg.clone()));
    host_map.insert("gpu".to_owned(), JsonValue::Null);
    host_map.insert("governor".to_owned(), JsonValue::Null);
    host_map.insert("virtualized".to_owned(), JsonValue::Null);
    JsonValue::Object(host_map)
}

fn reference_to_json(
    chrome: Option<&ChromeBinary>,
    jit_flags: Option<&[String]>,
    jitless_flags: Option<&[String]>,
) -> JsonValue {
    chrome.map_or(JsonValue::Null, |bin| {
        let mut ref_map = BTreeMap::new();
        ref_map.insert(
            "name".to_owned(),
            JsonValue::String("chrome-for-testing".to_owned()),
        );
        ref_map.insert("version".to_owned(), JsonValue::String(bin.version.clone()));
        ref_map.insert(
            "path".to_owned(),
            JsonValue::String(bin.path.display().to_string()),
        );
        ref_map.insert("sha256".to_owned(), JsonValue::String(bin.sha256.clone()));
        ref_map.insert(
            "jitFlags".to_owned(),
            jit_flags.map_or(JsonValue::Null, string_slice_json),
        );
        ref_map.insert(
            "jitlessFlags".to_owned(),
            jitless_flags.map_or(JsonValue::Null, string_slice_json),
        );
        JsonValue::Object(ref_map)
    })
}

#[allow(clippy::cast_precision_loss)]
fn row_to_json(row: &RowResult) -> JsonValue {
    let mut size_values = Vec::with_capacity(row.sizes.len());
    for size in &row.sizes {
        let aux_med = size.aux.as_ref().map(|s| s.stats.median);
        let jit_med = size.chrome_jit.as_ref().map(|s| s.stats.median);
        let jitless_med = size.chrome_jitless.as_ref().map(|s| s.stats.median);
        let mut s = BTreeMap::new();
        s.insert("n".to_owned(), JsonValue::Number(size.n as f64));
        s.insert("aux".to_owned(), opt_sample_json(size.aux.as_ref()));
        s.insert(
            "auxError".to_owned(),
            opt_string_json(size.aux_error.clone()),
        );
        s.insert(
            "chromeJit".to_owned(),
            opt_sample_json(size.chrome_jit.as_ref()),
        );
        s.insert(
            "chromeJitless".to_owned(),
            opt_sample_json(size.chrome_jitless.as_ref()),
        );
        s.insert(
            "auxOverJit".to_owned(),
            opt_number_json(ratio_opt(aux_med, jit_med)),
        );
        s.insert(
            "auxOverJitless".to_owned(),
            opt_number_json(ratio_opt(aux_med, jitless_med)),
        );
        s.insert(
            "checksumMismatch".to_owned(),
            opt_string_json(size.checksum_mismatch.clone()),
        );
        size_values.push(JsonValue::Object(s));
    }

    let mut scaling = BTreeMap::new();
    scaling.insert(
        "auxRatio2nOverN".to_owned(),
        opt_number_json(row.aux_ratio_2n_over_n),
    );
    scaling.insert(
        "auxRatio4nOver2n".to_owned(),
        opt_number_json(row.aux_ratio_4n_over_2n),
    );
    scaling.insert("maxAuxRatio".to_owned(), opt_number_json(row.max_aux_ratio));
    scaling.insert(
        "chromeJitMaxRatio".to_owned(),
        opt_number_json(row.chrome_jit_max_ratio),
    );
    scaling.insert(
        "chromeJitlessMaxRatio".to_owned(),
        opt_number_json(row.chrome_jitless_max_ratio),
    );
    scaling.insert(
        "limit".to_owned(),
        finite_number_json(row.spec.scaling_limit),
    );
    scaling.insert(
        "status".to_owned(),
        JsonValue::String(row.status.to_owned()),
    );
    scaling.insert("reason".to_owned(), opt_string_json(row.reason.clone()));

    let mut map = BTreeMap::new();
    map.insert("name".to_owned(), JsonValue::String(row.spec.name.clone()));
    map.insert(
        "category".to_owned(),
        JsonValue::String(row.spec.category.clone()),
    );
    map.insert("file".to_owned(), JsonValue::String(row.spec.file.clone()));
    map.insert(
        "expectedComplexity".to_owned(),
        JsonValue::String(row.spec.expected_complexity.clone()),
    );
    map.insert(
        "baseN".to_owned(),
        JsonValue::Number(row.spec.base_n as f64),
    );
    map.insert("sizes".to_owned(), JsonValue::Array(size_values));
    map.insert("scaling".to_owned(), JsonValue::Object(scaling));
    JsonValue::Object(map)
}

fn opt_sample_json(sample: Option<&EngineSample>) -> JsonValue {
    let Some(sample) = sample else {
        return JsonValue::Null;
    };
    let mut map = BTreeMap::new();
    map.insert(
        "samplesMs".to_owned(),
        JsonValue::Array(
            sample
                .stats
                .samples
                .iter()
                .map(|v| finite_number_json(*v))
                .collect(),
        ),
    );
    map.insert(
        "medianMs".to_owned(),
        finite_number_json(sample.stats.median),
    );
    map.insert("madMs".to_owned(), finite_number_json(sample.stats.mad));
    map.insert("checksum".to_owned(), opt_number_json(sample.checksum));
    JsonValue::Object(map)
}

fn format_summary_table(rows: &[RowResult], chrome_version: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(version) = chrome_version {
        let _ = writeln!(out, "Reference: {version}");
    } else {
        out.push_str("Reference: none (--no-chrome)\n");
    }
    out.push_str(
        "| Workload | 4n | Aux ms (MAD) | Jitless ms | JIT ms | Aux/Jitless | Aux/JIT | 2n/n | 4n/2n | Status |\n",
    );
    out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---|\n");
    for row in rows {
        let largest = row.sizes.last();
        let n4 = largest.map_or(0, |s| s.n);
        let aux_cell = largest.and_then(|s| s.aux.as_ref()).map_or_else(
            || "err".to_owned(),
            |a| format!("{:.2} ({:.2})", a.stats.median, a.stats.mad),
        );
        let jitless_med = largest
            .and_then(|s| s.chrome_jitless.as_ref())
            .map(|a| a.stats.median);
        let jit_med = largest
            .and_then(|s| s.chrome_jit.as_ref())
            .map(|a| a.stats.median);
        let aux_med = largest.and_then(|s| s.aux.as_ref()).map(|a| a.stats.median);
        let status = match row.status {
            "pass" => "PASS",
            "fail" => "FAIL",
            _ => "ERROR",
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.spec.name,
            n4,
            aux_cell,
            fmt_ms(jitless_med),
            fmt_ms(jit_med),
            fmt_ratio(ratio_opt(aux_med, jitless_med)),
            fmt_ratio(ratio_opt(aux_med, jit_med)),
            fmt_ratio(row.aux_ratio_2n_over_n),
            fmt_ratio(row.aux_ratio_4n_over_2n),
            status,
        );
    }
    out
}

fn fmt_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "null".to_owned(), |v| format!("{v:.2}"))
}

fn fmt_ratio(value: Option<f64>) -> String {
    value.map_or_else(|| "null".to_owned(), |v| format!("{v:.2}x"))
}

fn collect_host_info() -> HostInfo {
    let cpu = if cfg!(target_os = "macos") {
        command_output("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("model name"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_owned())
        })
    }
    .unwrap_or_else(|| "unknown".to_owned());

    let ram_bytes = if cfg!(target_os = "macos") {
        command_output("sysctl", &["-n", "hw.memsize"]).and_then(|s| s.parse::<u64>().ok())
    } else {
        fs::read_to_string("/proc/meminfo").ok().and_then(|text| {
            let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
            let kb = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
            Some(kb.saturating_mul(1024))
        })
    };

    let load_avg = if cfg!(target_os = "macos") {
        command_output("sysctl", &["-n", "vm.loadavg"])
    } else {
        fs::read_to_string("/proc/loadavg")
            .ok()
            .map(|s| s.trim().to_owned())
    };

    HostInfo {
        cpu,
        os: env::consts::OS.to_owned(),
        arch: env::consts::ARCH.to_owned(),
        kernel: command_output("uname", &["-r"]),
        ram_bytes,
        load_avg,
    }
}

fn git_output(args: &[&str]) -> Option<String> {
    command_output("git", args)
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let sec_of_day = secs % 86_400;
    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let second = sec_of_day % 60;
    // Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn as_object<'a>(
    value: &'a JsonValue,
    label: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    match value {
        JsonValue::Object(map) => Ok(map),
        _ => Err(format!("{label} must be a JSON object")),
    }
}

fn req_string(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("missing string field '{key}'"))
}

fn req_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    let value = obj
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| format!("missing numeric field '{key}'"))?;
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
        return Err(format!("field '{key}' must be a non-negative integer"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(value as u64)
}

fn as_positive_f64(value: &JsonValue, key: &str) -> Result<f64, String> {
    let number = value
        .as_f64()
        .ok_or_else(|| format!("field '{key}' must be a number"))?;
    if !number.is_finite() || number <= 0.0 {
        return Err(format!("field '{key}' must be a positive finite number"));
    }
    Ok(number)
}

fn finite_number_json(value: f64) -> JsonValue {
    if value.is_finite() {
        JsonValue::Number(value)
    } else {
        JsonValue::Null
    }
}

fn opt_number_json(value: Option<f64>) -> JsonValue {
    value.map_or(JsonValue::Null, finite_number_json)
}

fn opt_string_json(value: Option<String>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::String)
}

fn string_slice_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn json_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_and_ratios_detect_quadratic_and_handle_zero() -> Result<(), String> {
        let stats = compute_stats(vec![10.0, 12.0, 11.0, 20.0, 9.0])?;
        assert!((stats.median - 11.0).abs() < 1e-9);
        assert!((stats.mad - 1.0).abs() < 1e-9);
        assert_eq!(ratio_opt(Some(40.0), Some(10.0)), Some(4.0));
        assert_eq!(ratio_opt(Some(10.0), Some(0.0)), None);
        assert_eq!(max_opt(Some(1.9), Some(3.8)), Some(3.8));
        Ok(())
    }

    #[test]
    fn extracts_and_unescapes_chrome_pre_payload() -> Result<(), String> {
        let dom = "<html><body><pre id=\"js-micro-result\">{&quot;results&quot;:[],&quot;tag&quot;:&quot;&lt;a&amp;b&gt;&quot;}</pre></body></html>";
        let payload = extract_pre_json(dom)?;
        assert_eq!(payload, "{\"results\":[],\"tag\":\"<a&b>\"}");
        Ok(())
    }

    #[test]
    fn parses_chrome_pin_version_from_toml() {
        let pins = "[oracle.node-v8]\nversion = \"26.13.1\"\n[oracle.chrome-for-testing]\nversion = \"160.0.8195.7\"\n";
        assert_eq!(
            parse_chrome_pin_version(pins).as_deref(),
            Some("160.0.8195.7")
        );
    }

    #[test]
    fn checksum_comparison_catches_mismatch() {
        assert_eq!(check_checksums(Some(42.0), Some(42.0), Some(42.0)), None);
        assert!(check_checksums(Some(42.0), Some(43.0), Some(42.0)).is_some());
    }
}
