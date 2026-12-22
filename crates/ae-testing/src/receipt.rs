#![forbid(unsafe_code)]

//! Canonical `aux-engine/receipt/2` receipt schema, validation, and emission.
//!
//! Spec: Aux Engine ROADMAP §9.2 (`aux-engine/receipt/2`) and §9.3 (anti-gaming rules).
//! Verdicts are never stored by runners; the scoreboard derives verdicts from
//! `selection`, `counts`, clean provenance, and per-case diagnostics.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ae_specgen::sha256::sha256_hex;
use ae_specgen::{JsonValue, parse_json, to_json_string_pretty};

/// Schema identifier for receipt v2 documents.
pub const RECEIPT_SCHEMA_V2: &str = "aux-engine/receipt/2";

const REQUIRED_TOP_LEVEL_KEYS: &[&str] = &[
    "schema",
    "gate",
    "runId",
    "engineSha",
    "dirty",
    "treeHash",
    "binarySha256",
    "buildProfile",
    "rustc",
    "rustflags",
    "argv",
    "toolSha",
    "startedAt",
    "endedAt",
    "host",
    "corpus",
    "selection",
    "counts",
    "tolerance",
    "timeoutMs",
    "processModel",
    "reference",
    "design",
    "estimate",
    "aa",
    "rawSamples",
];

/// Validation or emission error for an `aux-engine/receipt/2` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptError(pub String);

impl fmt::Display for ReceiptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReceiptError {}

fn err(message: impl Into<String>) -> ReceiptError {
    ReceiptError(message.into())
}

/// Host hardware and operating-system metadata recorded in every receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInfo {
    /// CPU brand or architecture string.
    pub cpu: Option<String>,
    /// GPU description string when cheaply probeable.
    pub gpu: Option<String>,
    /// Total installed RAM in bytes.
    pub ram_bytes: Option<u64>,
    /// Normalized operating system (`macos`, `linux`, `windows`, ...).
    pub os: String,
    /// Kernel release string.
    pub kernel: Option<String>,
    /// CPU frequency governor (Linux) when available.
    pub governor: Option<String>,
    /// Whether the host reports running under a hypervisor.
    pub virtualized: Option<bool>,
}

/// Corpus provenance recorded in every receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusInfo {
    /// Short corpus name (e.g. `test262`, `wpt`, `html5lib-tests`, `local-workload`).
    pub name: String,
    /// Pinned revision or commit identifier, if any.
    pub revision: Option<String>,
    /// SHA-256 hex digest of the corpus manifest or content, if available.
    pub digest: Option<String>,
    /// SHA-256 hex digest of local corpus patches, if any.
    pub patch_digest: Option<String>,
}

impl CorpusInfo {
    /// Creates a minimal corpus descriptor with unknown revision/digests set to `null`.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            revision: None,
            digest: None,
            patch_digest: None,
        }
    }
}

/// Whether the run covered the entire denominator or a filtered subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    /// Full un-filtered denominator.
    Full,
    /// Filtered, limited, or sharded subset.
    Subset,
}

impl SelectionKind {
    /// Serialized JSON token for this selection kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Subset => "subset",
        }
    }
}

/// Denominator selection metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionInfo {
    /// Whether the run is full or a subset.
    pub kind: SelectionKind,
    /// Filter/limit expression when subsetted (or optional label).
    pub expression: Option<String>,
    /// Total inventory size in the same unit as `counts.total`, when known.
    pub inventory_count: Option<u64>,
}

/// Reconciled outcome counters enforced on emit and parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReceiptCounts {
    /// Total items in the run denominator.
    pub total: u64,
    /// Executed items (`pass + fail + error + timeout + crash`).
    pub executed: u64,
    /// Passing items.
    pub pass: u64,
    /// Failing items.
    pub fail: u64,
    /// Harness/runner errors.
    pub error: u64,
    /// Timed-out items.
    pub timeout: u64,
    /// Crashed items.
    pub crash: u64,
    /// Explicitly skipped items.
    pub skip: u64,
    /// Unrun items remaining in the denominator.
    pub unrun: u64,
    /// Manual items requiring human execution.
    pub manual: u64,
}

impl ReceiptCounts {
    /// Builds reconciled counts by computing `executed` and `total` from leaf buckets.
    ///
    /// # Errors
    /// Returns [`ReceiptError`] if the summed counts overflow `u64`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_buckets(
        pass: u64,
        fail: u64,
        error: u64,
        timeout: u64,
        crash: u64,
        skip: u64,
        unrun: u64,
        manual: u64,
    ) -> Result<Self, ReceiptError> {
        let executed = pass
            .checked_add(fail)
            .and_then(|v| v.checked_add(error))
            .and_then(|v| v.checked_add(timeout))
            .and_then(|v| v.checked_add(crash))
            .ok_or_else(|| err("counts.executed overflow"))?;
        let total = executed
            .checked_add(skip)
            .and_then(|v| v.checked_add(unrun))
            .and_then(|v| v.checked_add(manual))
            .ok_or_else(|| err("counts.total overflow"))?;
        Ok(Self {
            total,
            executed,
            pass,
            fail,
            error,
            timeout,
            crash,
            skip,
            unrun,
            manual,
        })
    }

    /// Validates both sum invariants using checked arithmetic.
    ///
    /// # Errors
    /// Returns [`ReceiptError`] on overflow or mismatched `executed` / `total` sums.
    pub fn validate(&self) -> Result<(), ReceiptError> {
        let executed = self
            .pass
            .checked_add(self.fail)
            .and_then(|v| v.checked_add(self.error))
            .and_then(|v| v.checked_add(self.timeout))
            .and_then(|v| v.checked_add(self.crash))
            .ok_or_else(|| err("counts.executed overflow"))?;
        if self.executed != executed {
            return Err(err(format!(
                "counts.executed ({}) != pass+fail+error+timeout+crash ({executed})",
                self.executed
            )));
        }
        let total = self
            .executed
            .checked_add(self.skip)
            .and_then(|v| v.checked_add(self.unrun))
            .and_then(|v| v.checked_add(self.manual))
            .ok_or_else(|| err("counts.total overflow"))?;
        if self.total != total {
            return Err(err(format!(
                "counts.total ({}) != executed+skip+unrun+manual ({total})",
                self.total
            )));
        }
        Ok(())
    }
}

/// Reference engine descriptor for comparative runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceInfo {
    /// Reference engine name.
    pub name: String,
    /// Reference engine version string.
    pub version: Option<String>,
    /// Reference binary SHA-256 digest.
    pub sha256: Option<String>,
    /// Launch flags passed to the reference engine.
    pub flags: Vec<String>,
}

/// Experiment design parameters for benchmark/paired runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignInfo {
    /// Measured runs per sample.
    pub runs: Option<u64>,
    /// Fresh browser launches.
    pub launches: Option<u64>,
    /// Ordering scheme (`sorted-path`, `abba`, `single`, ...).
    pub order: Option<String>,
    /// Explicit seed stored as string to preserve full precision in JSON.
    pub seed: Option<String>,
}

/// Statistical estimate with optional 95% confidence interval.
#[derive(Debug, Clone, PartialEq)]
pub struct EstimateInfo {
    /// Metric name.
    pub metric: String,
    /// Point estimate.
    pub value: Option<f64>,
    /// Lower CI bound.
    pub ci_low: Option<f64>,
    /// Upper CI bound.
    pub ci_high: Option<f64>,
    /// Estimator method (`bootstrap-95`, `median`, ...).
    pub method: Option<String>,
}

/// A/A calibration confidence interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AaInfo {
    /// Lower CI bound.
    pub ci_low: Option<f64>,
    /// Upper CI bound.
    pub ci_high: Option<f64>,
}

/// Reference to the raw report/sample file accompanying the receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSamplesInfo {
    /// Portable relative POSIX path (no leading `/`, no `..`, no `\`).
    pub path: String,
    /// Lowercase SHA-256 hex digest of the raw file bytes.
    pub sha256: String,
}

/// Validated `aux-engine/receipt/2` document (never stores a `verdict`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReceiptV2 {
    /// Gate identifier.
    pub gate: String,
    /// Unique run identifier.
    pub run_id: String,
    /// 40-char lowercase git commit SHA.
    pub engine_sha: String,
    /// Always `false` for accepted receipts.
    pub dirty: bool,
    /// 40-char lowercase git tree SHA.
    pub tree_hash: String,
    /// 64-char lowercase SHA-256 digest of the runner/engine binary.
    pub binary_sha256: String,
    /// Build profile (`debug`, `release`, `release-pgo`, `dist`, `script`).
    pub build_profile: String,
    /// `rustc --version` output if available.
    pub rustc: Option<String>,
    /// `RUSTFLAGS` value if non-empty.
    pub rustflags: Option<String>,
    /// Exact invocation command line.
    pub argv: Vec<String>,
    /// 40-char lowercase git SHA of the tool source when known.
    pub tool_sha: Option<String>,
    /// RFC-3339 UTC start timestamp.
    pub started_at: String,
    /// RFC-3339 UTC end timestamp.
    pub ended_at: String,
    /// Host metadata.
    pub host: HostInfo,
    /// Corpus metadata.
    pub corpus: CorpusInfo,
    /// Selection metadata.
    pub selection: SelectionInfo,
    /// Reconciled outcome counts.
    pub counts: ReceiptCounts,
    /// Comparison tolerance descriptor, or `null`.
    pub tolerance: JsonValue,
    /// Per-case timeout in milliseconds, or `null`.
    pub timeout_ms: Option<u64>,
    /// Execution process model (`in-process`, `multi-process-sandboxed`, ...).
    pub process_model: String,
    /// Reference engine metadata for comparative runs.
    pub reference: Option<ReferenceInfo>,
    /// Statistical experiment design metadata.
    pub design: Option<DesignInfo>,
    /// Primary estimate metadata.
    pub estimate: Option<EstimateInfo>,
    /// A/A calibration interval metadata.
    pub aa: Option<AaInfo>,
    /// Raw report/sample file reference and SHA-256 digest.
    pub raw_samples: RawSamplesInfo,
}

/// Captured git provenance for the repository executing a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitState {
    /// 40-char lowercase commit SHA.
    pub engine_sha: String,
    /// 40-char lowercase tree SHA.
    pub tree_hash: String,
    /// Whether the working tree had uncommitted or untracked non-ignored changes.
    pub dirty: bool,
}

/// High-level inputs for emitting a sidecar v2 receipt from a Rust runner.
#[derive(Debug, Clone)]
pub struct EmitReceiptParams {
    /// Gate identifier.
    pub gate: String,
    /// Exact argv slice from the runner invocation.
    pub argv: Vec<String>,
    /// RFC-3339 UTC timestamp when execution began.
    pub started_at: String,
    /// RFC-3339 UTC timestamp when execution ended.
    pub ended_at: String,
    /// Corpus metadata.
    pub corpus: CorpusInfo,
    /// Selection metadata.
    pub selection: SelectionInfo,
    /// Reconciled counts.
    pub counts: ReceiptCounts,
    /// Tolerance descriptor (`JsonValue::Null` if none).
    pub tolerance: JsonValue,
    /// Per-case timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Process model description.
    pub process_model: String,
    /// Optional reference engine metadata.
    pub reference: Option<ReferenceInfo>,
    /// Optional experiment design metadata.
    pub design: Option<DesignInfo>,
    /// Optional statistical estimate metadata.
    pub estimate: Option<EstimateInfo>,
    /// Optional A/A interval metadata.
    pub aa: Option<AaInfo>,
    /// Optional pre-captured git state (captured before writing files inside the repo).
    pub git_state: Option<GitState>,
}

/// Computes the deterministic sidecar receipt path for a report file.
#[must_use]
pub fn receipt_path_for(report_path: &Path) -> PathBuf {
    let Some(name) = report_path.file_name().and_then(|value| value.to_str()) else {
        return report_path.with_extension("receipt.json");
    };
    let receipt_name = if let Some(stem) = name.strip_suffix(".json")
        && !stem.is_empty()
    {
        format!("{stem}.receipt.json")
    } else {
        format!("{name}.receipt.json")
    };
    report_path.with_file_name(receipt_name)
}

/// Formats the current wall-clock time as UTC RFC-3339 (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn now_rfc3339_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    format_unix_utc(secs)
}

/// Formats Unix epoch seconds as UTC RFC-3339 (`YYYY-MM-DDTHH:MM:SSZ`).
///
/// Uses Howard Hinnant's civil-from-days algorithm with no external crates.
#[must_use]
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let day_secs = secs % 86_400;
    let hour = day_secs / 3_600;
    let minute = (day_secs % 3_600) / 60;
    let second = day_secs % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Probes git HEAD commit, tree hash, and dirty status in `repo_root`.
///
/// # Errors
/// Returns [`ReceiptError`] if git fails to run or `repo_root` is not a git work tree.
pub fn probe_git(repo_root: &Path) -> Result<GitState, ReceiptError> {
    let engine_sha = git_stdout(repo_root, &["rev-parse", "HEAD"])?;
    let tree_hash = git_stdout(repo_root, &["rev-parse", "HEAD^{tree}"])?;
    let status = git_stdout(
        repo_root,
        &["status", "--porcelain", "--untracked-files=normal"],
    )?;
    Ok(GitState {
        engine_sha,
        tree_hash,
        dirty: !status.is_empty(),
    })
}

/// Probes host hardware and OS metadata using fast local primitives.
#[must_use]
pub fn probe_host() -> HostInfo {
    let os = normalize_os(std::env::consts::OS).to_owned();
    let kernel = command_line("uname", &["-r"]);
    let (cpu, gpu, ram_bytes, governor, virtualized) = if os == "macos" {
        let cpu = command_line("sysctl", &["-n", "machdep.cpu.brand_string"]);
        let ram = command_line("sysctl", &["-n", "hw.memsize"])
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&value| value > 0);
        let virt = command_line("sysctl", &["-n", "kern.hv_vmm_present"]).and_then(|value| {
            match value.as_str() {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            }
        });
        let gpu = probe_macos_gpu();
        (cpu, gpu, ram, None, virt)
    } else if os == "linux" {
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").ok();
        let cpu = cpuinfo.as_deref().and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, value)| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        });
        let virt = cpuinfo.as_deref().map(|text| {
            text.lines()
                .any(|line| line.starts_with("flags") && line.contains(" hypervisor"))
        });
        let ram = fs::read_to_string("/proc/meminfo").ok().and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("MemTotal:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
                .and_then(|kb| kb.checked_mul(1024))
                .filter(|&value| value > 0)
        });
        let governor = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|value| !value.is_empty());
        (cpu, None, ram, governor, virt)
    } else {
        (None, None, None, None, None)
    };
    HostInfo {
        cpu,
        gpu,
        ram_bytes,
        os,
        kernel,
        governor,
        virtualized,
    }
}

/// Detects the cargo build profile from the running executable path or debug assertions.
#[must_use]
pub fn detect_build_profile(binary_path: &Path) -> String {
    let text = binary_path.to_string_lossy().replace('\\', "/");
    for profile in ["release-pgo", "dist", "release", "debug"] {
        if text.contains(&format!("/{profile}/")) {
            return profile.to_owned();
        }
    }
    if cfg!(debug_assertions) {
        "debug".to_owned()
    } else {
        "release".to_owned()
    }
}

/// Returns the SHA-256 hex digest of a file's raw bytes.
///
/// # Errors
/// Returns [`ReceiptError`] if `path` cannot be read.
pub fn sha256_file(path: &Path) -> Result<String, ReceiptError> {
    let bytes = fs::read(path).map_err(|error| err(format!("read {}: {error}", path.display())))?;
    Ok(sha256_hex(&bytes))
}

/// Writes a validated `aux-engine/receipt/2` sidecar for `report_path`.
///
/// Refuses dirty git trees, missing/unreadable binaries, mismatched count sums,
/// or any invalid field before writing the sidecar file.
///
/// # Errors
/// Returns [`ReceiptError`] on dirty trees, I/O errors, or validation failures.
pub fn write_receipt_for_report(
    report_path: &Path,
    params: EmitReceiptParams,
) -> Result<PathBuf, ReceiptError> {
    let repo_root = resolve_repo_root();
    let binary_path = std::env::current_exe()
        .map_err(|error| err(format!("locate current executable: {error}")))?;
    write_receipt_for_report_with_paths(report_path, &repo_root, &binary_path, params)
}

/// Writes a validated `aux-engine/receipt/2` sidecar using explicit repository and binary paths.
///
/// # Errors
/// Returns [`ReceiptError`] on dirty trees, missing files, I/O errors, or validation failures.
pub fn write_receipt_for_report_with_paths(
    report_path: &Path,
    repo_root: &Path,
    binary_path: &Path,
    params: EmitReceiptParams,
) -> Result<PathBuf, ReceiptError> {
    let git = match params.git_state {
        Some(state) => state,
        None => probe_git(repo_root)?,
    };
    if git.dirty {
        return Err(err(
            "refusing to emit aux-engine/receipt/2 from a dirty git tree",
        ));
    }
    let binary_sha256 = sha256_file(binary_path)?;
    let raw_sha256 = sha256_file(report_path)?;
    let receipt_path = receipt_path_for(report_path);
    let raw_rel_name = report_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| err("report path has no valid UTF-8 filename"))?
        .to_owned();
    let short_sha = git.engine_sha.get(..8).unwrap_or(&git.engine_sha);
    let run_id = format!("{}-{short_sha}", params.started_at);
    let rustflags = std::env::var("RUSTFLAGS")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let rustc = command_line("rustc", &["--version"]);

    let receipt = ReceiptV2 {
        gate: params.gate,
        run_id,
        engine_sha: git.engine_sha.clone(),
        dirty: git.dirty,
        tree_hash: git.tree_hash,
        binary_sha256,
        build_profile: detect_build_profile(binary_path),
        rustc,
        rustflags,
        argv: params.argv,
        tool_sha: Some(git.engine_sha),
        started_at: params.started_at,
        ended_at: params.ended_at,
        host: probe_host(),
        corpus: params.corpus,
        selection: params.selection,
        counts: params.counts,
        tolerance: params.tolerance,
        timeout_ms: params.timeout_ms,
        process_model: params.process_model,
        reference: params.reference,
        design: params.design,
        estimate: params.estimate,
        aa: params.aa,
        raw_samples: RawSamplesInfo {
            path: raw_rel_name,
            sha256: raw_sha256,
        },
    };

    let json = serialize_receipt(&receipt)?;
    if let Some(parent) = receipt_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| err(format!("create {}: {error}", parent.display())))?;
    }
    fs::write(&receipt_path, json)
        .map_err(|error| err(format!("write {}: {error}", receipt_path.display())))?;
    Ok(receipt_path)
}

/// Validates and serializes a [`ReceiptV2`] as canonical pretty JSON.
///
/// # Errors
/// Returns [`ReceiptError`] if validation or round-trip parsing fails.
pub fn serialize_receipt(receipt: &ReceiptV2) -> Result<String, ReceiptError> {
    validate_receipt(receipt)?;
    let value = receipt_to_json(receipt);
    let encoded = format!("{}\n", to_json_string_pretty(&value));
    // Re-parse and validate the encoded bytes so serialization can never drift from parsing.
    parse_receipt_json(&encoded)?;
    Ok(encoded)
}

/// Parses and strictly validates an `aux-engine/receipt/2` JSON document.
///
/// # Errors
/// Returns [`ReceiptError`] on malformed JSON or any schema/invariant violation.
pub fn parse_receipt_json(text: &str) -> Result<ReceiptV2, ReceiptError> {
    let root = parse_json(text).map_err(|error| err(format!("invalid JSON: {error}")))?;
    parse_receipt_value(&root)
}

/// Validates a parsed [`JsonValue`] as an `aux-engine/receipt/2` document.
///
/// # Errors
/// Returns [`ReceiptError`] on missing, extra forbidden (`verdict`), or invalid fields.
#[allow(clippy::too_many_lines)]
pub fn parse_receipt_value(root: &JsonValue) -> Result<ReceiptV2, ReceiptError> {
    let obj = expect_object(root, "receipt")?;
    if obj.contains_key("verdict") {
        return Err(err(
            "receipt must not store 'verdict' (computed by scoreboard)",
        ));
    }
    for key in REQUIRED_TOP_LEVEL_KEYS {
        if !obj.contains_key(*key) {
            return Err(err(format!("receipt missing required field '{key}'")));
        }
    }

    let schema = req_non_empty_str(obj, "schema", "receipt")?;
    if schema != RECEIPT_SCHEMA_V2 {
        return Err(err(format!(
            "receipt.schema: expected '{RECEIPT_SCHEMA_V2}', got '{schema}'"
        )));
    }
    let gate = req_non_empty_str(obj, "gate", "receipt")?;
    let run_id = req_non_empty_str(obj, "runId", "receipt")?;
    let engine_sha = req_hex_str(obj, "engineSha", 40, "receipt")?;
    let dirty = req_bool(obj, "dirty", "receipt")?;
    if dirty {
        return Err(err(
            "receipt.dirty must be false (refusing receipt from a dirty tree)",
        ));
    }
    let tree_hash = req_hex_str(obj, "treeHash", 40, "receipt")?;
    let binary_sha256 = req_hex_str(obj, "binarySha256", 64, "receipt")?;
    let build_profile = req_non_empty_str(obj, "buildProfile", "receipt")?;
    let rustc = opt_non_empty_str(obj, "rustc", "receipt")?;
    let rustflags = opt_str(obj, "rustflags", "receipt")?;
    let argv = req_string_array(obj, "argv", "receipt", true)?;
    let tool_sha = opt_hex_str(obj, "toolSha", 40, "receipt")?;
    let started_at = req_rfc3339(obj, "startedAt", "receipt")?;
    let ended_at = req_rfc3339(obj, "endedAt", "receipt")?;
    if parse_rfc3339_key(&ended_at)? < parse_rfc3339_key(&started_at)? {
        return Err(err("receipt.endedAt must be >= receipt.startedAt"));
    }

    let host_obj = req_object(obj, "host", "receipt")?;
    let host = HostInfo {
        cpu: opt_non_empty_str(host_obj, "cpu", "receipt.host")?,
        gpu: opt_non_empty_str(host_obj, "gpu", "receipt.host")?,
        ram_bytes: opt_positive_u64(host_obj, "ramBytes", "receipt.host")?,
        os: req_non_empty_str(host_obj, "os", "receipt.host")?,
        kernel: opt_non_empty_str(host_obj, "kernel", "receipt.host")?,
        governor: opt_non_empty_str(host_obj, "governor", "receipt.host")?,
        virtualized: opt_bool(host_obj, "virtualized", "receipt.host")?,
    };

    let corpus_obj = req_object(obj, "corpus", "receipt")?;
    let corpus = CorpusInfo {
        name: req_non_empty_str(corpus_obj, "name", "receipt.corpus")?,
        revision: opt_non_empty_str(corpus_obj, "revision", "receipt.corpus")?,
        digest: opt_hex_str(corpus_obj, "digest", 64, "receipt.corpus")?,
        patch_digest: opt_hex_str(corpus_obj, "patchDigest", 64, "receipt.corpus")?,
    };

    let counts_obj = req_object(obj, "counts", "receipt")?;
    let counts = ReceiptCounts {
        total: req_u64(counts_obj, "total", "receipt.counts")?,
        executed: req_u64(counts_obj, "executed", "receipt.counts")?,
        pass: req_u64(counts_obj, "pass", "receipt.counts")?,
        fail: req_u64(counts_obj, "fail", "receipt.counts")?,
        error: req_u64(counts_obj, "error", "receipt.counts")?,
        timeout: req_u64(counts_obj, "timeout", "receipt.counts")?,
        crash: req_u64(counts_obj, "crash", "receipt.counts")?,
        skip: req_u64(counts_obj, "skip", "receipt.counts")?,
        unrun: req_u64(counts_obj, "unrun", "receipt.counts")?,
        manual: req_u64(counts_obj, "manual", "receipt.counts")?,
    };
    counts.validate()?;

    let sel_obj = req_object(obj, "selection", "receipt")?;
    let kind = match req_non_empty_str(sel_obj, "kind", "receipt.selection")?.as_str() {
        "full" => SelectionKind::Full,
        "subset" => SelectionKind::Subset,
        other => {
            return Err(err(format!(
                "receipt.selection.kind: expected 'full' or 'subset', got '{other}'"
            )));
        }
    };
    let expression = opt_non_empty_str(sel_obj, "expression", "receipt.selection")?;
    let inventory_count = opt_u64(sel_obj, "inventoryCount", "receipt.selection")?;
    let selection = SelectionInfo {
        kind,
        expression,
        inventory_count,
    };
    validate_selection(&selection, &counts)?;

    let tolerance = obj
        .get("tolerance")
        .cloned()
        .ok_or_else(|| err("receipt missing required field 'tolerance'"))?;
    let timeout_ms = opt_positive_u64(obj, "timeoutMs", "receipt")?;
    let process_model = req_non_empty_str(obj, "processModel", "receipt")?;

    let reference = match req_value(obj, "reference", "receipt")? {
        JsonValue::Null => None,
        other => {
            let ref_obj = expect_object(other, "receipt.reference")?;
            Some(ReferenceInfo {
                name: req_non_empty_str(ref_obj, "name", "receipt.reference")?,
                version: opt_non_empty_str(ref_obj, "version", "receipt.reference")?,
                sha256: opt_hex_str(ref_obj, "sha256", 64, "receipt.reference")?,
                flags: req_string_array(ref_obj, "flags", "receipt.reference", false)?,
            })
        }
    };

    let design = match req_value(obj, "design", "receipt")? {
        JsonValue::Null => None,
        other => {
            let d_obj = expect_object(other, "receipt.design")?;
            let seed = match req_value(d_obj, "seed", "receipt.design")? {
                JsonValue::Null => None,
                JsonValue::String(text) if !text.is_empty() => Some(text.clone()),
                val @ JsonValue::Number(_) => val
                    .as_u64()
                    .map(|n| n.to_string())
                    .ok_or_else(|| err("receipt.design.seed: expected a non-negative integer"))
                    .map(Some)?,
                _ => {
                    return Err(err(
                        "receipt.design.seed: expected non-empty string, non-negative integer, or null",
                    ));
                }
            };
            Some(DesignInfo {
                runs: opt_positive_u64(d_obj, "runs", "receipt.design")?,
                launches: opt_positive_u64(d_obj, "launches", "receipt.design")?,
                order: opt_non_empty_str(d_obj, "order", "receipt.design")?,
                seed,
            })
        }
    };

    let estimate = match req_value(obj, "estimate", "receipt")? {
        JsonValue::Null => None,
        other => {
            let e_obj = expect_object(other, "receipt.estimate")?;
            let ci_low = opt_finite_f64(e_obj, "ciLow", "receipt.estimate")?;
            let ci_high = opt_finite_f64(e_obj, "ciHigh", "receipt.estimate")?;
            check_ci_order(ci_low, ci_high, "receipt.estimate")?;
            Some(EstimateInfo {
                metric: req_non_empty_str(e_obj, "metric", "receipt.estimate")?,
                value: opt_finite_f64(e_obj, "value", "receipt.estimate")?,
                ci_low,
                ci_high,
                method: opt_non_empty_str(e_obj, "method", "receipt.estimate")?,
            })
        }
    };

    let aa = match req_value(obj, "aa", "receipt")? {
        JsonValue::Null => None,
        other => {
            let a_obj = expect_object(other, "receipt.aa")?;
            let ci_low = opt_finite_f64(a_obj, "ciLow", "receipt.aa")?;
            let ci_high = opt_finite_f64(a_obj, "ciHigh", "receipt.aa")?;
            check_ci_order(ci_low, ci_high, "receipt.aa")?;
            Some(AaInfo { ci_low, ci_high })
        }
    };

    let raw_obj = req_object(obj, "rawSamples", "receipt")?;
    let raw_path = req_non_empty_str(raw_obj, "path", "receipt.rawSamples")?;
    validate_relative_posix_path(&raw_path, "receipt.rawSamples.path")?;
    let raw_sha = req_hex_str(raw_obj, "sha256", 64, "receipt.rawSamples")?;

    Ok(ReceiptV2 {
        gate,
        run_id,
        engine_sha,
        dirty,
        tree_hash,
        binary_sha256,
        build_profile,
        rustc,
        rustflags,
        argv,
        tool_sha,
        started_at,
        ended_at,
        host,
        corpus,
        selection,
        counts,
        tolerance,
        timeout_ms,
        process_model,
        reference,
        design,
        estimate,
        aa,
        raw_samples: RawSamplesInfo {
            path: raw_path,
            sha256: raw_sha,
        },
    })
}

/// Validates all invariants on an in-memory [`ReceiptV2`].
///
/// # Errors
/// Returns [`ReceiptError`] if any required field, invariant, or digest is invalid.
pub fn validate_receipt(receipt: &ReceiptV2) -> Result<(), ReceiptError> {
    if receipt.dirty {
        return Err(err(
            "receipt.dirty must be false (refusing receipt from a dirty tree)",
        ));
    }
    check_non_empty(&receipt.gate, "receipt.gate")?;
    check_non_empty(&receipt.run_id, "receipt.runId")?;
    check_hex(&receipt.engine_sha, 40, "receipt.engineSha")?;
    check_hex(&receipt.tree_hash, 40, "receipt.treeHash")?;
    check_hex(&receipt.binary_sha256, 64, "receipt.binarySha256")?;
    check_non_empty(&receipt.build_profile, "receipt.buildProfile")?;
    if receipt.argv.is_empty() {
        return Err(err("receipt.argv must not be empty"));
    }
    if let Some(sha) = &receipt.tool_sha {
        check_hex(sha, 40, "receipt.toolSha")?;
    }
    if parse_rfc3339_key(&receipt.ended_at)? < parse_rfc3339_key(&receipt.started_at)? {
        return Err(err("receipt.endedAt must be >= receipt.startedAt"));
    }
    check_non_empty(&receipt.host.os, "receipt.host.os")?;
    check_non_empty(&receipt.corpus.name, "receipt.corpus.name")?;
    receipt.counts.validate()?;
    validate_selection(&receipt.selection, &receipt.counts)?;
    if receipt.timeout_ms == Some(0) {
        return Err(err("receipt.timeoutMs must be positive when present"));
    }
    check_non_empty(&receipt.process_model, "receipt.processModel")?;
    if let Some(estimate) = &receipt.estimate {
        check_ci_order(estimate.ci_low, estimate.ci_high, "receipt.estimate")?;
    }
    if let Some(aa) = &receipt.aa {
        check_ci_order(aa.ci_low, aa.ci_high, "receipt.aa")?;
    }
    validate_relative_posix_path(&receipt.raw_samples.path, "receipt.rawSamples.path")?;
    check_hex(&receipt.raw_samples.sha256, 64, "receipt.rawSamples.sha256")?;
    Ok(())
}

fn validate_selection(
    selection: &SelectionInfo,
    counts: &ReceiptCounts,
) -> Result<(), ReceiptError> {
    if let Some(inventory) = selection.inventory_count {
        if inventory < counts.total {
            return Err(err(format!(
                "receipt.selection.inventoryCount ({inventory}) < counts.total ({})",
                counts.total
            )));
        }
        if selection.kind == SelectionKind::Full && inventory != counts.total {
            return Err(err(format!(
                "receipt.selection.inventoryCount ({inventory}) must equal counts.total ({}) for full selection",
                counts.total
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn receipt_to_json(receipt: &ReceiptV2) -> JsonValue {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(RECEIPT_SCHEMA_V2.to_owned()),
    );
    root.insert("gate".to_owned(), JsonValue::String(receipt.gate.clone()));
    root.insert(
        "runId".to_owned(),
        JsonValue::String(receipt.run_id.clone()),
    );
    root.insert(
        "engineSha".to_owned(),
        JsonValue::String(receipt.engine_sha.clone()),
    );
    root.insert("dirty".to_owned(), JsonValue::Bool(receipt.dirty));
    root.insert(
        "treeHash".to_owned(),
        JsonValue::String(receipt.tree_hash.clone()),
    );
    root.insert(
        "binarySha256".to_owned(),
        JsonValue::String(receipt.binary_sha256.clone()),
    );
    root.insert(
        "buildProfile".to_owned(),
        JsonValue::String(receipt.build_profile.clone()),
    );
    root.insert("rustc".to_owned(), opt_json_str(receipt.rustc.as_deref()));
    root.insert(
        "rustflags".to_owned(),
        opt_json_str(receipt.rustflags.as_deref()),
    );
    root.insert(
        "argv".to_owned(),
        JsonValue::Array(
            receipt
                .argv
                .iter()
                .cloned()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    root.insert(
        "toolSha".to_owned(),
        opt_json_str(receipt.tool_sha.as_deref()),
    );
    root.insert(
        "startedAt".to_owned(),
        JsonValue::String(receipt.started_at.clone()),
    );
    root.insert(
        "endedAt".to_owned(),
        JsonValue::String(receipt.ended_at.clone()),
    );
    root.insert(
        "host".to_owned(),
        JsonValue::Object(BTreeMap::from([
            ("cpu".to_owned(), opt_json_str(receipt.host.cpu.as_deref())),
            ("gpu".to_owned(), opt_json_str(receipt.host.gpu.as_deref())),
            ("ramBytes".to_owned(), opt_json_u64(receipt.host.ram_bytes)),
            ("os".to_owned(), JsonValue::String(receipt.host.os.clone())),
            (
                "kernel".to_owned(),
                opt_json_str(receipt.host.kernel.as_deref()),
            ),
            (
                "governor".to_owned(),
                opt_json_str(receipt.host.governor.as_deref()),
            ),
            (
                "virtualized".to_owned(),
                receipt
                    .host
                    .virtualized
                    .map_or(JsonValue::Null, JsonValue::Bool),
            ),
        ])),
    );
    root.insert(
        "corpus".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "name".to_owned(),
                JsonValue::String(receipt.corpus.name.clone()),
            ),
            (
                "revision".to_owned(),
                opt_json_str(receipt.corpus.revision.as_deref()),
            ),
            (
                "digest".to_owned(),
                opt_json_str(receipt.corpus.digest.as_deref()),
            ),
            (
                "patchDigest".to_owned(),
                opt_json_str(receipt.corpus.patch_digest.as_deref()),
            ),
        ])),
    );
    root.insert(
        "selection".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "kind".to_owned(),
                JsonValue::String(receipt.selection.kind.as_str().to_owned()),
            ),
            (
                "expression".to_owned(),
                opt_json_str(receipt.selection.expression.as_deref()),
            ),
            (
                "inventoryCount".to_owned(),
                opt_json_u64(receipt.selection.inventory_count),
            ),
        ])),
    );
    root.insert(
        "counts".to_owned(),
        JsonValue::Object(BTreeMap::from([
            ("total".to_owned(), json_u64(receipt.counts.total)),
            ("executed".to_owned(), json_u64(receipt.counts.executed)),
            ("pass".to_owned(), json_u64(receipt.counts.pass)),
            ("fail".to_owned(), json_u64(receipt.counts.fail)),
            ("error".to_owned(), json_u64(receipt.counts.error)),
            ("timeout".to_owned(), json_u64(receipt.counts.timeout)),
            ("crash".to_owned(), json_u64(receipt.counts.crash)),
            ("skip".to_owned(), json_u64(receipt.counts.skip)),
            ("unrun".to_owned(), json_u64(receipt.counts.unrun)),
            ("manual".to_owned(), json_u64(receipt.counts.manual)),
        ])),
    );
    root.insert("tolerance".to_owned(), receipt.tolerance.clone());
    root.insert("timeoutMs".to_owned(), opt_json_u64(receipt.timeout_ms));
    root.insert(
        "processModel".to_owned(),
        JsonValue::String(receipt.process_model.clone()),
    );
    root.insert(
        "reference".to_owned(),
        receipt
            .reference
            .as_ref()
            .map_or(JsonValue::Null, |reference| {
                JsonValue::Object(BTreeMap::from([
                    ("name".to_owned(), JsonValue::String(reference.name.clone())),
                    (
                        "version".to_owned(),
                        opt_json_str(reference.version.as_deref()),
                    ),
                    (
                        "sha256".to_owned(),
                        opt_json_str(reference.sha256.as_deref()),
                    ),
                    (
                        "flags".to_owned(),
                        JsonValue::Array(
                            reference
                                .flags
                                .iter()
                                .cloned()
                                .map(JsonValue::String)
                                .collect(),
                        ),
                    ),
                ]))
            }),
    );
    root.insert(
        "design".to_owned(),
        receipt.design.as_ref().map_or(JsonValue::Null, |design| {
            JsonValue::Object(BTreeMap::from([
                ("runs".to_owned(), opt_json_u64(design.runs)),
                ("launches".to_owned(), opt_json_u64(design.launches)),
                ("order".to_owned(), opt_json_str(design.order.as_deref())),
                ("seed".to_owned(), opt_json_str(design.seed.as_deref())),
            ]))
        }),
    );
    root.insert(
        "estimate".to_owned(),
        receipt
            .estimate
            .as_ref()
            .map_or(JsonValue::Null, |estimate| {
                JsonValue::Object(BTreeMap::from([
                    (
                        "metric".to_owned(),
                        JsonValue::String(estimate.metric.clone()),
                    ),
                    ("value".to_owned(), opt_json_f64(estimate.value)),
                    ("ciLow".to_owned(), opt_json_f64(estimate.ci_low)),
                    ("ciHigh".to_owned(), opt_json_f64(estimate.ci_high)),
                    (
                        "method".to_owned(),
                        opt_json_str(estimate.method.as_deref()),
                    ),
                ]))
            }),
    );
    root.insert(
        "aa".to_owned(),
        receipt.aa.map_or(JsonValue::Null, |aa| {
            JsonValue::Object(BTreeMap::from([
                ("ciLow".to_owned(), opt_json_f64(aa.ci_low)),
                ("ciHigh".to_owned(), opt_json_f64(aa.ci_high)),
            ]))
        }),
    );
    root.insert(
        "rawSamples".to_owned(),
        JsonValue::Object(BTreeMap::from([
            (
                "path".to_owned(),
                JsonValue::String(receipt.raw_samples.path.clone()),
            ),
            (
                "sha256".to_owned(),
                JsonValue::String(receipt.raw_samples.sha256.clone()),
            ),
        ])),
    );
    JsonValue::Object(root)
}

#[allow(clippy::cast_precision_loss)]
const fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

fn opt_json_u64(value: Option<u64>) -> JsonValue {
    value.map_or(JsonValue::Null, json_u64)
}

fn opt_json_f64(value: Option<f64>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::Number)
}

fn opt_json_str(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, |text| JsonValue::String(text.to_owned()))
}

fn resolve_repo_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Ok(top) = git_stdout(&cwd, &["rev-parse", "--show-toplevel"]) {
        return PathBuf::from(top);
    }
    cwd
}

fn git_stdout(repo_root: &Path, args: &[&str]) -> Result<String, ReceiptError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .map_err(|error| err(format!("spawn git {}: {error}", args.join(" "))))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(err(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn command_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn probe_macos_gpu() -> Option<String> {
    let output = Command::new("ioreg")
        .args(["-r", "-d", "1", "-c", "IOAccelerator"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("\"model\" = \"")
            && let Some(model) = rest.strip_suffix('"')
            && !model.is_empty()
        {
            return Some(model.to_owned());
        }
    }
    None
}

fn normalize_os(raw: &str) -> &str {
    match raw {
        "darwin" => "macos",
        "win32" => "windows",
        other => other,
    }
}

fn expect_object<'a>(
    value: &'a JsonValue,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, ReceiptError> {
    value
        .as_object()
        .ok_or_else(|| err(format!("{context}: expected a JSON object")))
}

fn req_value<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a JsonValue, ReceiptError> {
    obj.get(key)
        .ok_or_else(|| err(format!("{context}: missing required field '{key}'")))
}

fn req_object<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, ReceiptError> {
    let value = req_value(obj, key, context)?;
    expect_object(value, &format!("{context}.{key}"))
}

fn req_bool(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<bool, ReceiptError> {
    req_value(obj, key, context)?
        .as_bool()
        .ok_or_else(|| err(format!("{context}.{key}: expected a boolean")))
}

fn opt_bool(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<bool>, ReceiptError> {
    match req_value(obj, key, context)? {
        JsonValue::Null => Ok(None),
        JsonValue::Bool(value) => Ok(Some(*value)),
        _ => Err(err(format!("{context}.{key}: expected a boolean or null"))),
    }
}

fn req_u64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<u64, ReceiptError> {
    req_value(obj, key, context)?
        .as_u64()
        .ok_or_else(|| err(format!("{context}.{key}: expected a non-negative integer")))
}

fn opt_u64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<u64>, ReceiptError> {
    match req_value(obj, key, context)? {
        JsonValue::Null => Ok(None),
        value => value.as_u64().map(Some).ok_or_else(|| {
            err(format!(
                "{context}.{key}: expected a non-negative integer or null"
            ))
        }),
    }
}

fn opt_positive_u64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<u64>, ReceiptError> {
    let value = opt_u64(obj, key, context)?;
    if value == Some(0) {
        return Err(err(format!(
            "{context}.{key}: expected a positive integer or null"
        )));
    }
    Ok(value)
}

fn opt_finite_f64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<f64>, ReceiptError> {
    match req_value(obj, key, context)? {
        JsonValue::Null => Ok(None),
        JsonValue::Number(value) if value.is_finite() => Ok(Some(*value)),
        _ => Err(err(format!(
            "{context}.{key}: expected a finite number or null"
        ))),
    }
}

fn req_non_empty_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<String, ReceiptError> {
    let text = req_value(obj, key, context)?
        .as_str()
        .ok_or_else(|| err(format!("{context}.{key}: expected a string")))?;
    check_non_empty(text, &format!("{context}.{key}"))?;
    Ok(text.to_owned())
}

fn opt_non_empty_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<String>, ReceiptError> {
    match req_value(obj, key, context)? {
        JsonValue::Null => Ok(None),
        JsonValue::String(text) => {
            check_non_empty(text, &format!("{context}.{key}"))?;
            Ok(Some(text.clone()))
        }
        _ => Err(err(format!("{context}.{key}: expected a string or null"))),
    }
}

fn opt_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<String>, ReceiptError> {
    match req_value(obj, key, context)? {
        JsonValue::Null => Ok(None),
        JsonValue::String(text) => Ok(Some(text.clone())),
        _ => Err(err(format!("{context}.{key}: expected a string or null"))),
    }
}

fn req_hex_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    len: usize,
    context: &str,
) -> Result<String, ReceiptError> {
    let text = req_non_empty_str(obj, key, context)?;
    check_hex(&text, len, &format!("{context}.{key}"))?;
    Ok(text)
}

fn opt_hex_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    len: usize,
    context: &str,
) -> Result<Option<String>, ReceiptError> {
    let value = opt_non_empty_str(obj, key, context)?;
    if let Some(text) = &value {
        check_hex(text, len, &format!("{context}.{key}"))?;
    }
    Ok(value)
}

fn req_string_array(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
    non_empty: bool,
) -> Result<Vec<String>, ReceiptError> {
    let items = req_value(obj, key, context)?
        .as_array()
        .ok_or_else(|| err(format!("{context}.{key}: expected an array")))?;
    if non_empty && items.is_empty() {
        return Err(err(format!("{context}.{key}: must not be empty")));
    }
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let text = item
            .as_str()
            .ok_or_else(|| err(format!("{context}.{key}[{index}]: expected a string")))?;
        out.push(text.to_owned());
    }
    Ok(out)
}

fn check_non_empty(text: &str, field: &str) -> Result<(), ReceiptError> {
    if text.trim().is_empty() {
        return Err(err(format!("{field}: must not be empty")));
    }
    Ok(())
}

fn check_hex(text: &str, len: usize, field: &str) -> Result<(), ReceiptError> {
    let valid = text.len() == len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !valid {
        return Err(err(format!(
            "{field}: expected {len} lowercase hex characters"
        )));
    }
    Ok(())
}

fn check_ci_order(
    ci_low: Option<f64>,
    ci_high: Option<f64>,
    context: &str,
) -> Result<(), ReceiptError> {
    if let (Some(low), Some(high)) = (ci_low, ci_high)
        && low > high
    {
        return Err(err(format!(
            "{context}.ciLow ({low}) exceeds ciHigh ({high})"
        )));
    }
    Ok(())
}

fn validate_relative_posix_path(path: &str, field: &str) -> Result<(), ReceiptError> {
    if path.starts_with('/') || path.contains('\\') {
        return Err(err(format!("{field}: must be a relative POSIX path")));
    }
    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(err(format!(
            "{field}: must not contain empty, '.', or '..' segments"
        )));
    }
    Ok(())
}

fn req_rfc3339(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<String, ReceiptError> {
    let text = req_non_empty_str(obj, key, context)?;
    let _ = parse_rfc3339_key(&text)?;
    Ok(text)
}

fn parse_rfc3339_key(text: &str) -> Result<i128, ReceiptError> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(err(format!("invalid RFC-3339 timestamp '{text}'")));
    }
    let year = parse_digits(&text[0..4], text)?;
    let month = parse_digits(&text[5..7], text)?;
    let day = parse_digits(&text[8..10], text)?;
    let hour = parse_digits(&text[11..13], text)?;
    let minute = parse_digits(&text[14..16], text)?;
    let second = parse_digits(&text[17..19], text)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(err(format!("invalid RFC-3339 timestamp '{text}'")));
    }
    let mut rest = &text[19..];
    let mut nanos: i128 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot
            .find(|ch: char| !ch.is_ascii_digit())
            .ok_or_else(|| err(format!("invalid RFC-3339 timestamp '{text}'")))?;
        if digits == 0 {
            return Err(err(format!("invalid RFC-3339 timestamp '{text}'")));
        }
        let frac_str = &after_dot[..digits];
        let mut scale = 100_000_000_i128;
        for byte in frac_str.bytes().take(9) {
            nanos += i128::from(byte - b'0') * scale;
            scale /= 10;
        }
        rest = &after_dot[digits..];
    }
    let offset_secs: i128 = if rest == "Z" {
        0
    } else if rest.len() == 6 && rest.as_bytes()[3] == b':' {
        let sign: i128 = match rest.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return Err(err(format!("invalid RFC-3339 timestamp '{text}'"))),
        };
        let off_h = i128::from(parse_digits(&rest[1..3], text)?);
        let off_m = i128::from(parse_digits(&rest[4..6], text)?);
        if off_h > 23 || off_m > 59 {
            return Err(err(format!("invalid RFC-3339 timestamp '{text}'")));
        }
        sign * (off_h * 3_600 + off_m * 60)
    } else {
        return Err(err(format!("invalid RFC-3339 timestamp '{text}'")));
    };
    let days = days_from_civil(i64::from(year), month, day);
    let total_secs = i128::from(days) * 86_400
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second)
        - offset_secs;
    Ok(total_secs * 1_000_000_000 + nanos)
}

fn parse_digits(slice: &str, whole: &str) -> Result<u32, ReceiptError> {
    if !slice.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(err(format!("invalid RFC-3339 timestamp '{whole}'")));
    }
    slice
        .parse::<u32>()
        .map_err(|_| err(format!("invalid RFC-3339 timestamp '{whole}'")))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let yoe = adjusted_year - era * 400;
    let mp = if month > 2 {
        i64::from(month) - 3
    } else {
        i64::from(month) + 9
    };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/testing/fixtures/evidence/receipt-v2")
    }

    #[test]
    fn valid_golden_fixtures_parse_and_round_trip() -> Result<(), ReceiptError> {
        for name in [
            "golden-valid-conformance.json",
            "golden-valid-benchmark.json",
        ] {
            let path = fixtures_dir().join(name);
            let text = fs::read_to_string(&path)
                .map_err(|error| err(format!("read {}: {error}", path.display())))?;
            let parsed = parse_receipt_json(&text)?;
            assert!(!parsed.dirty);
            let serialized = serialize_receipt(&parsed)?;
            let reparsed = parse_receipt_json(&serialized)?;
            assert_eq!(parsed, reparsed);
        }
        Ok(())
    }

    #[test]
    fn invalid_golden_fixtures_are_refused() -> Result<(), ReceiptError> {
        let cases = [
            ("golden-invalid-dirty.json", "dirty"),
            ("golden-invalid-counts-sum.json", "counts"),
            ("golden-invalid-executed-sum.json", "executed"),
            ("golden-invalid-missing-binary-sha.json", "binarySha256"),
            ("golden-invalid-verdict-present.json", "verdict"),
            ("golden-invalid-bool-count.json", "integer"),
            ("golden-invalid-ci-order.json", "ciLow"),
            ("golden-invalid-engine-sha.json", "engineSha"),
            ("golden-invalid-raw-path.json", "rawSamples.path"),
            ("golden-invalid-inventory.json", "inventoryCount"),
        ];
        for (name, needle) in cases {
            let path = fixtures_dir().join(name);
            let text = fs::read_to_string(&path)
                .map_err(|error| err(format!("read {}: {error}", path.display())))?;
            let result = parse_receipt_json(&text);
            let message = result
                .err()
                .ok_or_else(|| err(format!("{name} unexpectedly passed")))?
                .0;
            assert!(
                message.contains(needle),
                "{name}: expected '{needle}' in '{message}'"
            );
        }
        Ok(())
    }

    #[test]
    fn receipt_path_mapping_matches_python_and_ts() {
        assert_eq!(
            receipt_path_for(Path::new("/tmp/run/report.json")),
            PathBuf::from("/tmp/run/report.receipt.json")
        );
        assert_eq!(
            receipt_path_for(Path::new("/tmp/run/output.txt")),
            PathBuf::from("/tmp/run/output.txt.receipt.json")
        );
    }

    #[test]
    fn refuses_dirty_git_state_on_emit() -> Result<(), ReceiptError> {
        let temp = std::env::temp_dir().join(format!("ae-receipt-dirty-{}", std::process::id()));
        fs::create_dir_all(&temp).map_err(|error| err(error.to_string()))?;
        let report = temp.join("report.json");
        let binary = temp.join("runner");
        fs::write(&report, "{}\n").map_err(|error| err(error.to_string()))?;
        fs::write(&binary, "bin").map_err(|error| err(error.to_string()))?;

        let outcome = write_receipt_for_report_with_paths(
            &report,
            &temp,
            &binary,
            EmitReceiptParams {
                gate: "test/dirty-control".to_owned(),
                argv: vec!["runner".to_owned()],
                started_at: "2026-12-22T15:00:00Z".to_owned(),
                ended_at: "2026-12-22T15:00:01Z".to_owned(),
                corpus: CorpusInfo::named("unit"),
                selection: SelectionInfo {
                    kind: SelectionKind::Full,
                    expression: None,
                    inventory_count: Some(1),
                },
                counts: ReceiptCounts::from_buckets(1, 0, 0, 0, 0, 0, 0, 0)?,
                tolerance: JsonValue::Null,
                timeout_ms: None,
                process_model: "in-process".to_owned(),
                reference: None,
                design: None,
                estimate: None,
                aa: None,
                git_state: Some(GitState {
                    engine_sha: "a".repeat(40),
                    tree_hash: "b".repeat(40),
                    dirty: true,
                }),
            },
        );
        let _ = fs::remove_dir_all(&temp);
        let message = outcome
            .err()
            .ok_or_else(|| err("dirty emit unexpectedly succeeded"))?
            .0;
        assert!(message.contains("dirty"), "unexpected error: {message}");
        Ok(())
    }

    #[test]
    fn utc_formatting_handles_known_epoch_dates() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_766_415_600), "2025-12-22T15:00:00Z");
    }

    #[test]
    fn rfc3339_rejects_impossible_calendar_dates_and_leap_second() {
        assert!(parse_rfc3339_key("2026-02-31T00:00:00Z").is_err());
        assert!(parse_rfc3339_key("2026-02-29T00:00:00Z").is_err());
        assert!(parse_rfc3339_key("2024-02-29T00:00:00Z").is_ok());
        assert!(parse_rfc3339_key("2026-04-31T00:00:00Z").is_err());
        assert!(parse_rfc3339_key("2026-12-22T23:59:60Z").is_err());
    }
}
