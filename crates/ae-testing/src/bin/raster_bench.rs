#![forbid(unsafe_code)]

//! CPU rasterizer throughput, accuracy, and isolated peak-RSS benchmark (R19).
//!
//! Benchmarks [`ae_raster::CpuRasterizer`] (8×8 scalar reference oracle) against
//! [`ae_raster::FastCpuRasterizer`] across thread counts `1..=N`, pixel formats
//! (`rgba8`, `rgba-f16`, `rgba-f32`), analytic AA vs 8×8, and runtime-dispatched
//! SIMD vs forced scalar. Each config runs in its own child subprocess via
//! `--single-config` so peak RSS is measured per configuration with zero `unsafe`.
//!
//! Usage:
//! `raster_bench --out <json> [--threads 1,2,4] [--width W] [--height H]`
//! `             [--iterations N] [--warmup N] [--scene page|vector|blur|all]`

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use ae_raster::{
    ColorSpace, CpuRasterizer, DEFAULT_TILE_SIZE, DisplayCommand, DisplayScene, FastCpuRasterizer,
    FastRasterOptions, FillRule, GradientKind, GradientSpace, GradientStop, Image, LayerFilter,
    LinearColor, LinearGradient, Path, PathBuilder, PixelFormat, Rect, SimdBackend,
};
use ae_specgen::{JsonValue, parse_json, to_json_string_pretty};
use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, EstimateInfo, ReceiptCounts, ReferenceInfo,
    SelectionInfo, SelectionKind, now_rfc3339_utc, probe_git, write_receipt_for_report,
};

fn main() {
    if let Err(err) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "raster-bench: {err}");
        std::process::exit(1);
    }
}

#[derive(Clone, Debug)]
struct BenchArgs {
    out: Option<PathBuf>,
    width: u32,
    height: u32,
    iterations: usize,
    warmup: usize,
    threads: Vec<usize>,
    single_config: Option<String>,
    check_oracle: Option<String>,
    scene: String,
    compare_oracle: bool,
}

fn default_thread_sweep() -> Vec<usize> {
    let max_threads = std::thread::available_parallelism().map_or(1, usize::from);
    let mut sweep = vec![1];
    let mut current = 2;
    while current < max_threads {
        sweep.push(current);
        current *= 2;
    }
    if max_threads > 1 {
        sweep.push(max_threads);
    }
    sweep
}

fn parse_positive_usize(raw: &str, flag: &str) -> Result<usize, String> {
    let value = raw
        .parse::<usize>()
        .map_err(|_| format!("invalid {flag}"))?;
    if value == 0 {
        return Err(format!("{flag} must be >= 1"));
    }
    Ok(value)
}

fn parse_u32(raw: &str, flag: &str) -> Result<u32, String> {
    raw.parse::<u32>().map_err(|_| format!("invalid {flag}"))
}

fn parse_args(args: &[String]) -> Result<BenchArgs, String> {
    let mut parsed = BenchArgs {
        out: None,
        width: 1920,
        height: 1080,
        iterations: 5,
        warmup: 1,
        threads: default_thread_sweep(),
        single_config: None,
        check_oracle: None,
        scene: "all".to_owned(),
        compare_oracle: true,
    };
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: &mut usize| -> Result<&str, String> {
            *idx += 1;
            args.get(*idx)
                .map(String::as_str)
                .ok_or_else(|| format!("missing {flag} value"))
        };
        match flag {
            "--out" => parsed.out = Some(PathBuf::from(next(&mut i)?)),
            "--width" => parsed.width = parse_u32(next(&mut i)?, "--width")?,
            "--height" => parsed.height = parse_u32(next(&mut i)?, "--height")?,
            "--iterations" => parsed.iterations = parse_positive_usize(next(&mut i)?, flag)?,
            "--warmup" => parsed.warmup = next(&mut i)?.parse().map_err(|_| "invalid --warmup")?,
            "--threads" => parsed.threads = parse_thread_list(next(&mut i)?)?,
            "--single-config" => parsed.single_config = Some(next(&mut i)?.to_owned()),
            "--check-oracle" => parsed.check_oracle = Some(next(&mut i)?.to_owned()),
            "--scene" => parsed.scene.clone_from(&next(&mut i)?.to_owned()),
            "--no-oracle" => parsed.compare_oracle = false,
            other => return Err(format!("unknown argument '{other}'")),
        }
        i += 1;
    }
    if parsed.single_config.is_none() && parsed.check_oracle.is_none() && parsed.out.is_none() {
        return Err("missing required --out <json>".to_owned());
    }
    if parsed.width == 0 || parsed.height == 0 {
        return Err("dimensions must be non-zero".to_owned());
    }
    Ok(parsed)
}

fn parse_thread_list(raw: &str) -> Result<Vec<usize>, String> {
    let threads = raw
        .split(',')
        .map(|part| parse_positive_usize(part.trim(), "--threads"))
        .collect::<Result<Vec<_>, _>>()?;
    if threads.is_empty() {
        return Err("--threads must list positive integers".to_owned());
    }
    Ok(threads)
}

fn config_list(threads: &[usize]) -> Vec<String> {
    let mut configs = vec!["oracle".to_owned()];
    for &t in threads {
        configs.push(format!("fast:rgba-f16:simd:analytic:{t}"));
    }
    configs.push("fast:rgba-f16:scalar:analytic:1".to_owned());
    configs.push("fast:rgba-f16:simd:ss8:1".to_owned());
    configs.push("fast:rgba8:simd:analytic:1".to_owned());
    configs.push("fast:rgba-f32:simd:analytic:1".to_owned());
    configs
}

#[allow(clippy::cast_precision_loss)]
fn execute() -> Result<(), String> {
    let raw_args: Vec<String> = env::args().collect();
    let args = parse_args(&raw_args)?;
    if let Some(ref cfg) = args.single_config {
        return run_single_config(&args, cfg);
    }
    if let Some(ref cfg) = args.check_oracle {
        return run_oracle_diff(&args, cfg);
    }
    let out_path = args.out.as_ref().ok_or("missing --out")?;
    let started_at = now_rfc3339_utc();
    let git_state = env::current_dir().ok().and_then(|cwd| probe_git(&cwd).ok());
    let scenes: Vec<&str> = if args.scene == "all" {
        vec!["page", "vector", "blur"]
    } else {
        vec![args.scene.as_str()]
    };
    let configs = config_list(&args.threads);
    let exe = env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut rows = Vec::new();
    let mut best_mpix_s = 0.0_f64;

    for scene_name in &scenes {
        for cfg in &configs {
            let map = run_child_row(&exe, &args, scene_name, cfg)?;
            if *scene_name == "page"
                && cfg.starts_with("fast:rgba-f16:simd:analytic:")
                && let Some(JsonValue::Number(mpix)) = map.get("medianMpixPerSec")
            {
                best_mpix_s = best_mpix_s.max(*mpix);
            }
            rows.push(JsonValue::Object(map));
        }
    }

    let ended_at = now_rfc3339_utc();
    let report = build_report_json(&args, rows.clone());
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
    }
    fs::write(out_path, to_json_string_pretty(&report))
        .map_err(|e| format!("write {}: {e}", out_path.display()))?;

    let counts = ReceiptCounts::from_buckets(rows.len() as u64, 0, 0, 0, 0, 0, 0, 0)
        .map_err(|e| e.to_string())?;
    let receipt_path = write_receipt_for_report(
        out_path,
        EmitReceiptParams {
            gate: "raster-bench".to_owned(),
            argv: raw_args,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("synthetic-raster-scenes"),
            selection: SelectionInfo {
                kind: SelectionKind::Full,
                expression: None,
                inventory_count: Some(counts.total),
            },
            counts,
            tolerance: JsonValue::String(
                "<=1 LSB vs 8x8 oracle except analytic AA edges".to_owned(),
            ),
            timeout_ms: None,
            process_model: "isolated-subprocess-per-config".to_owned(),
            reference: Some(ReferenceInfo {
                name: "ae-raster-cpu-oracle-8x8".to_owned(),
                version: None,
                sha256: None,
                flags: vec![],
            }),
            design: Some(DesignInfo {
                runs: Some(args.iterations as u64),
                launches: Some(rows.len() as u64),
                order: Some("sequential-per-config".to_owned()),
                seed: None,
            }),
            estimate: Some(EstimateInfo {
                metric: "page_best_mpix_per_sec".to_owned(),
                value: Some(best_mpix_s),
                ci_low: None,
                ci_high: None,
                method: Some("median".to_owned()),
            }),
            aa: None,
            git_state,
        },
    )
    .map_err(|e| format!("write receipt: {e}"))?;

    let _ = writeln!(
        std::io::stdout().lock(),
        "raster-bench: wrote {} ({} rows) and receipt {}",
        out_path.display(),
        rows.len(),
        receipt_path.display()
    );
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn build_report_json(args: &BenchArgs, rows: Vec<JsonValue>) -> JsonValue {
    let mut report = BTreeMap::new();
    report.insert(
        "schema".to_owned(),
        JsonValue::String("aux-engine/raster-bench/1".to_owned()),
    );
    report.insert("width".to_owned(), JsonValue::Number(f64::from(args.width)));
    report.insert(
        "height".to_owned(),
        JsonValue::Number(f64::from(args.height)),
    );
    report.insert(
        "tileSize".to_owned(),
        JsonValue::Number(f64::from(DEFAULT_TILE_SIZE)),
    );
    report.insert(
        "simdDetected".to_owned(),
        JsonValue::String(SimdBackend::detect().name().to_owned()),
    );
    report.insert(
        "iterations".to_owned(),
        JsonValue::Number(args.iterations as f64),
    );
    report.insert("warmup".to_owned(), JsonValue::Number(args.warmup as f64));
    report.insert("rows".to_owned(), JsonValue::Array(rows));
    JsonValue::Object(report)
}

#[allow(clippy::cast_precision_loss)]
fn run_child_row(
    exe: &PathBuf,
    args: &BenchArgs,
    scene_name: &str,
    cfg: &str,
) -> Result<BTreeMap<String, JsonValue>, String> {
    let mut cmd = Command::new(exe);
    cmd.args([
        "--single-config",
        cfg,
        "--scene",
        scene_name,
        "--width",
        &args.width.to_string(),
        "--height",
        &args.height.to_string(),
        "--iterations",
        &args.iterations.to_string(),
        "--warmup",
        &args.warmup.to_string(),
        "--no-oracle",
    ]);
    let output = measure_subprocess_peak_rss(&mut cmd)?;
    let parsed = parse_json(&output.stdout_json)
        .map_err(|e| format!("parse child json for {scene_name}/{cfg}: {e}"))?;
    let JsonValue::Object(mut map) = parsed else {
        return Err("child output must be a JSON object".to_owned());
    };
    map.insert(
        "peakRssBytes".to_owned(),
        output
            .peak_rss_bytes
            .map_or(JsonValue::Null, |rss| JsonValue::Number(rss as f64)),
    );
    if args.compare_oracle && cfg != "oracle" {
        let mut diff_cmd = Command::new(exe);
        diff_cmd.args([
            "--check-oracle",
            cfg,
            "--scene",
            scene_name,
            "--width",
            &args.width.to_string(),
            "--height",
            &args.height.to_string(),
        ]);
        let diff_out = diff_cmd
            .output()
            .map_err(|e| format!("spawn oracle diff: {e}"))?;
        if !diff_out.status.success() {
            return Err(format!(
                "oracle diff failed ({}): {}",
                diff_out.status,
                String::from_utf8_lossy(&diff_out.stderr)
            ));
        }
        let diff_stdout =
            String::from_utf8(diff_out.stdout).map_err(|e| format!("diff stdout utf8: {e}"))?;
        let diff_parsed = parse_json(&diff_stdout)
            .map_err(|e| format!("parse oracle diff json for {scene_name}/{cfg}: {e}"))?;
        let JsonValue::Object(diff_map) = diff_parsed else {
            return Err("oracle diff output must be a JSON object".to_owned());
        };
        if let Some(v) = diff_map.get("maxLsbVsOracle") {
            map.insert("maxLsbVsOracle".to_owned(), v.clone());
        }
        if let Some(v) = diff_map.get("diffPixels") {
            map.insert("diffPixels".to_owned(), v.clone());
        }
    }
    Ok(map)
}

struct ChildResult {
    stdout_json: String,
    peak_rss_bytes: Option<u64>,
}

fn measure_subprocess_peak_rss(cmd: &mut Command) -> Result<ChildResult, String> {
    let out = if cfg!(target_os = "macos") {
        let mut timed = Command::new("/usr/bin/time");
        timed.arg("-l").arg(cmd.get_program()).args(cmd.get_args());
        timed.output().map_err(|e| format!("spawn time: {e}"))?
    } else {
        cmd.output().map_err(|e| format!("spawn child: {e}"))?
    };
    if !out.status.success() {
        return Err(format!(
            "child failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let peak = if cfg!(target_os = "macos") {
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .find_map(|line| {
                let trimmed = line.trim();
                trimmed
                    .ends_with("maximum resident set size")
                    .then(|| trimmed.split_whitespace().next()?.parse::<u64>().ok())
                    .flatten()
            })
    } else {
        None
    };
    Ok(ChildResult {
        stdout_json: String::from_utf8(out.stdout)
            .map_err(|e| format!("child stdout utf8: {e}"))?,
        peak_rss_bytes: peak,
    })
}

struct ConfigOutcome {
    image: Image,
    timings_ms: Vec<f64>,
    format: &'static str,
    simd: &'static str,
    aa: &'static str,
    threads: usize,
    working_bytes: usize,
}

fn time_raster(
    warmup: usize,
    iterations: usize,
    mut run: impl FnMut() -> Result<Image, ae_raster::RasterError>,
) -> Result<(Image, Vec<f64>), String> {
    for _ in 0..warmup {
        let _ = run().map_err(|e| e.to_string())?;
    }
    let mut times = Vec::with_capacity(iterations);
    let mut last = None;
    for _ in 0..iterations {
        let start = Instant::now();
        let img = run().map_err(|e| e.to_string())?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        last = Some(img);
    }
    Ok((last.ok_or("no sample")?, times))
}

fn execute_config(
    args: &BenchArgs,
    scene: &DisplayScene,
    cfg: &str,
) -> Result<ConfigOutcome, String> {
    let pixel_count = (args.width as usize).saturating_mul(args.height as usize);
    if cfg == "oracle" {
        let raster = CpuRasterizer::new();
        let (image, timings_ms) =
            time_raster(args.warmup, args.iterations, || raster.rasterize(scene))?;
        return Ok(ConfigOutcome {
            image,
            timings_ms,
            format: "rgba-f32-oracle",
            simd: "scalar",
            aa: "ss8",
            threads: 1,
            working_bytes: pixel_count.saturating_mul(16),
        });
    }
    let parts: Vec<&str> = cfg.split(':').collect();
    if parts.len() != 5 || parts[0] != "fast" {
        return Err(format!("invalid config '{cfg}'"));
    }
    let format = match parts[1] {
        "rgba8" => PixelFormat::Rgba8,
        "rgba-f16" => PixelFormat::RgbaF16,
        "rgba-f32" => PixelFormat::RgbaF32,
        other => return Err(format!("unknown format '{other}'")),
    };
    let simd = if parts[2] == "scalar" {
        SimdBackend::Scalar
    } else {
        SimdBackend::detect()
    };
    let analytic_aa = parts[3] == "analytic";
    let threads = parse_positive_usize(parts[4], "config threads")?;
    let raster = FastCpuRasterizer::with_options(FastRasterOptions {
        tile_size: DEFAULT_TILE_SIZE,
        threads,
        format,
        simd,
        analytic_aa,
    });
    let (image, timings_ms) =
        time_raster(args.warmup, args.iterations, || raster.rasterize(scene))?;
    let tile_bytes = (DEFAULT_TILE_SIZE as usize) * (DEFAULT_TILE_SIZE as usize) * 16 * threads;
    let working_bytes = if args.scene == "blur" {
        pixel_count.saturating_mul(16)
    } else {
        tile_bytes.saturating_add(pixel_count.saturating_mul(4))
    };
    Ok(ConfigOutcome {
        image,
        timings_ms,
        format: format.name(),
        simd: simd.name(),
        aa: if analytic_aa { "analytic" } else { "ss8" },
        threads,
        working_bytes,
    })
}

#[allow(clippy::cast_precision_loss)]
fn run_single_config(args: &BenchArgs, cfg: &str) -> Result<(), String> {
    let scene = build_scene(&args.scene, args.width, args.height).map_err(|e| e.to_string())?;
    let outcome = execute_config(args, &scene, cfg)?;
    let (max_lsb, diff_px) = if args.compare_oracle && cfg != "oracle" {
        let oracle = CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|e| e.to_string())?;
        diff_images(&oracle, &outcome.image)
    } else {
        (0, 0)
    };
    let mpix = (f64::from(args.width) * f64::from(args.height)) / 1_000_000.0;
    let median_ms = median(&outcome.timings_ms);
    let mad_ms = mad(&outcome.timings_ms, median_ms);
    let median_mpix_s = if median_ms > 0.0 {
        mpix / (median_ms / 1000.0)
    } else {
        0.0
    };

    let mut obj = BTreeMap::new();
    obj.insert("scene".to_owned(), JsonValue::String(args.scene.clone()));
    obj.insert("config".to_owned(), JsonValue::String(cfg.to_owned()));
    obj.insert(
        "format".to_owned(),
        JsonValue::String(outcome.format.to_owned()),
    );
    obj.insert(
        "simd".to_owned(),
        JsonValue::String(outcome.simd.to_owned()),
    );
    obj.insert("aa".to_owned(), JsonValue::String(outcome.aa.to_owned()));
    obj.insert(
        "threads".to_owned(),
        JsonValue::Number(outcome.threads as f64),
    );
    obj.insert("medianMs".to_owned(), JsonValue::Number(median_ms));
    obj.insert("madMs".to_owned(), JsonValue::Number(mad_ms));
    obj.insert(
        "medianMpixPerSec".to_owned(),
        JsonValue::Number(median_mpix_s),
    );
    obj.insert(
        "workingBytesEstimate".to_owned(),
        JsonValue::Number(outcome.working_bytes as f64),
    );
    obj.insert(
        "maxLsbVsOracle".to_owned(),
        JsonValue::Number(f64::from(max_lsb)),
    );
    obj.insert("diffPixels".to_owned(), JsonValue::Number(diff_px as f64));
    obj.insert(
        "rawMs".to_owned(),
        JsonValue::Array(
            outcome
                .timings_ms
                .into_iter()
                .map(JsonValue::Number)
                .collect(),
        ),
    );
    let _ = writeln!(
        std::io::stdout().lock(),
        "{}",
        to_json_string_pretty(&JsonValue::Object(obj))
    );
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
fn run_oracle_diff(args: &BenchArgs, cfg: &str) -> Result<(), String> {
    let scene = build_scene(&args.scene, args.width, args.height).map_err(|e| e.to_string())?;
    let mut single_args = args.clone();
    single_args.warmup = 0;
    single_args.iterations = 1;
    let outcome = execute_config(&single_args, &scene, cfg)?;
    let oracle = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|e| e.to_string())?;
    let (max_lsb, diff_px) = diff_images(&oracle, &outcome.image);
    let mut obj = BTreeMap::new();
    obj.insert(
        "maxLsbVsOracle".to_owned(),
        JsonValue::Number(f64::from(max_lsb)),
    );
    obj.insert("diffPixels".to_owned(), JsonValue::Number(diff_px as f64));
    let _ = writeln!(
        std::io::stdout().lock(),
        "{}",
        to_json_string_pretty(&JsonValue::Object(obj))
    );
    Ok(())
}

fn diff_images(a: &Image, b: &Image) -> (u8, usize) {
    let mut max_d = 0_u8;
    let mut diff_px = 0_usize;
    for (pa, pb) in a
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0)
    {
        let d = pa
            .iter()
            .zip(pb)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        if d > 0 {
            diff_px += 1;
            max_d = max_d.max(d);
        }
    }
    (max_d, diff_px)
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        f64::midpoint(sorted[mid - 1], sorted[mid])
    }
}

fn mad(values: &[f64], med: f64) -> f64 {
    let devs: Vec<f64> = values.iter().map(|v| (v - med).abs()).collect();
    median(&devs)
}

#[allow(clippy::cast_precision_loss)]
fn build_scene(
    name: &str,
    width: u32,
    height: u32,
) -> Result<DisplayScene, ae_raster::RasterError> {
    let w = width as f32;
    let h = height as f32;
    match name {
        "page" => build_page_scene(width, height, w, h),
        "vector" => build_vector_scene(width, height, w, h),
        "blur" => build_blur_scene(width, height, w, h),
        other => Err(ae_raster::RasterError::Validation(format!(
            "unknown scene '{other}'"
        ))),
    }
}

#[allow(clippy::cast_precision_loss)]
fn build_page_scene(
    width: u32,
    height: u32,
    w: f32,
    h: f32,
) -> Result<DisplayScene, ae_raster::RasterError> {
    let mut cmds = vec![
        DisplayCommand::SolidRect {
            rect: Rect::new(0.0, 0.0, w, 64.0)?,
            color: LinearColor::new(0.08, 0.1, 0.14, 1.0)?,
            clip: None,
        },
        DisplayCommand::LinearGradientRect {
            rect: Rect::new(0.0, 64.0, w, 240.0)?,
            gradient: LinearGradient {
                x0: 0.0,
                y0: 64.0,
                x1: w,
                y1: 240.0,
                start_color: LinearColor::new(0.12, 0.25, 0.65, 1.0)?,
                end_color: LinearColor::new(0.04, 0.55, 0.72, 1.0)?,
                start_pos: 0.0,
                end_pos: 1.0,
                interpolation: ColorSpace::Srgb,
            },
            clip: None,
        },
    ];
    let (cols, rows) = (6_u32, 5_u32);
    let card_w = (w - 140.0) / (cols as f32);
    let card_h = (h - 280.0) / (rows as f32);
    for r in 0..rows {
        for c in 0..cols {
            let x0 = 40.0 + (c as f32) * (card_w + 12.0);
            let y0 = 260.0 + (r as f32) * (card_h + 10.0);
            cmds.push(DisplayCommand::SolidRect {
                rect: Rect::new(x0, y0, x0 + card_w, y0 + card_h)?,
                color: LinearColor::new(0.98, 0.98, 0.99, 0.85)?,
                clip: None,
            });
            cmds.push(DisplayCommand::SolidRect {
                rect: Rect::new(x0 + 12.0, y0 + 12.0, x0 + card_w - 12.0, y0 + 28.0)?,
                color: LinearColor::new(0.15, 0.2, 0.35, 0.65)?,
                clip: None,
            });
        }
    }
    DisplayScene::new(
        width,
        height,
        LinearColor::new(0.93, 0.94, 0.96, 1.0)?,
        cmds,
    )
}

#[allow(clippy::cast_precision_loss)]
fn build_vector_scene(
    width: u32,
    height: u32,
    w: f32,
    h: f32,
) -> Result<DisplayScene, ae_raster::RasterError> {
    let mut cmds = Vec::new();
    for i in 0..24_u32 {
        let cx = ((i % 6) as f32 + 0.5) * (w / 6.0);
        let cy = ((i / 6) as f32 + 0.5) * (h / 4.0);
        let r = w.min(h) / 11.0;
        cmds.push(DisplayCommand::FillGradient {
            path: star_path(cx, cy, r, r * 0.45, 7)?,
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Radial {
                cx,
                cy,
                rx: r,
                ry: r,
            },
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: LinearColor::new(0.95, 0.35, 0.1, 0.9)?,
                },
                GradientStop {
                    offset: 1.0,
                    color: LinearColor::new(0.1, 0.25, 0.9, 0.75)?,
                },
            ],
            repeating: false,
            space: GradientSpace::Srgb,
            clip: None,
        });
    }
    DisplayScene::new(width, height, LinearColor::WHITE, cmds)
}

fn build_blur_scene(
    width: u32,
    height: u32,
    w: f32,
    h: f32,
) -> Result<DisplayScene, ae_raster::RasterError> {
    DisplayScene::new(
        width,
        height,
        LinearColor::new(0.92, 0.94, 0.97, 1.0)?,
        vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, w, h * 0.5)?,
                color: LinearColor::new(0.1, 0.35, 0.75, 1.0)?,
                clip: None,
            },
            DisplayCommand::BeginLayer,
            DisplayCommand::SolidRect {
                rect: Rect::new(w * 0.2, h * 0.2, w * 0.8, h * 0.8)?,
                color: LinearColor::new(0.9, 0.2, 0.3, 0.75)?,
                clip: None,
            },
            DisplayCommand::EndLayer {
                opacity: 0.85,
                filter: LayerFilter::Blur { radius: 8.0 },
            },
        ],
    )
}

#[allow(clippy::cast_precision_loss)]
fn star_path(
    cx: f32,
    cy: f32,
    outer: f32,
    inner: f32,
    points: u32,
) -> Result<Path, ae_raster::RasterError> {
    let mut b = PathBuilder::new();
    let total = points * 2;
    for i in 0..total {
        let angle = (i as f32) * std::f32::consts::PI / (points as f32);
        let r = if i % 2 == 0 { outer } else { inner };
        let x = cx + r * angle.cos();
        let y = cy + r * angle.sin();
        if i == 0 {
            b.move_to(x, y)?;
        } else {
            b.line_to(x, y)?;
        }
    }
    b.close();
    Ok(b.finish())
}
