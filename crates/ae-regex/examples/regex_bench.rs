//! Deterministic microbenchmark for heavy regular-expression workloads.
//!
//! Each workload executes a fixed number of iterations and prints total and
//! per-iteration wall time plus a checksum of the observable result, so a run
//! can be compared before and after an engine change on the same host.
//!
//! Run with:
//!
//! ```text
//! cargo run --release -p ae-regex --example regex_bench
//! ```

#![forbid(unsafe_code)]

use std::io::Write as _;
use std::time::Instant;

use ae_regex::{RegExp, RegexError};

struct Workload {
    name: &'static str,
    pattern: &'static str,
    flags: &'static str,
    input: Vec<u16>,
    iterations: u32,
}

fn main() -> Result<(), String> {
    let workloads = workloads();
    let mut out = std::io::stdout().lock();
    writeln!(out, "workload\titerations\ttotal_ms\tper_iter_ms\tchecksum")
        .map_err(|error| error.to_string())?;
    for workload in workloads {
        let compiled =
            RegExp::compile(workload.pattern, workload.flags).map_err(|error| error.to_string())?;
        // Warm one execution so lazy tables are not attributed to iteration 1.
        let mut checksum =
            accumulate(&compiled, &workload.input).map_err(|error| error.to_string())?;
        let started = Instant::now();
        for _ in 0..workload.iterations {
            checksum = checksum.wrapping_add(
                accumulate(&compiled, &workload.input).map_err(|error| error.to_string())?,
            );
        }
        let elapsed = started.elapsed();
        let total_ms = elapsed.as_secs_f64() * 1_000.0;
        let iterations = f64::from(workload.iterations);
        writeln!(
            out,
            "{}\t{}\t{:.3}\t{:.3}\t{}",
            workload.name,
            workload.iterations,
            total_ms,
            total_ms / iterations,
            checksum
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn accumulate(re: &RegExp, input: &[u16]) -> Result<u64, RegexError> {
    let found = re.exec_units(input, 0, false)?;
    Ok(found.map_or(0, |m| {
        let start = u64::try_from(m.start).unwrap_or(u64::MAX);
        let end = u64::try_from(m.end).unwrap_or(u64::MAX);
        let mut value = start ^ (end << 32);
        for units in m.groups.iter().flatten() {
            value = value
                .wrapping_mul(1_000_003)
                .wrapping_add(u64::try_from(units.len()).unwrap_or(u64::MAX));
        }
        value
    }))
}

fn is_space(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

fn workloads() -> Vec<Workload> {
    // Heavy character-class escape negative case: a long input with no
    // whitespace forces an unanchored `/\s/` search across every position.
    let no_space_bmp = {
        let mut units = Vec::new();
        for unit in 0..=u16::MAX {
            if !is_space(u32::from(unit)) {
                units.push(unit);
            }
        }
        let mut input = Vec::with_capacity(units.len() * 32);
        for _ in 0..32 {
            input.extend_from_slice(&units);
        }
        input
    };
    let no_space_unicode = {
        let mut units = Vec::new();
        for cp in 0..=0x10_FFFFu32 {
            let Some(ch) = char::from_u32(cp) else {
                continue;
            };
            if !is_space(cp) {
                let mut buf = [0u16; 2];
                units.extend_from_slice(ch.encode_utf16(&mut buf));
            }
        }
        units
    };
    let letter_run: Vec<u16> = "a".repeat(200_000).encode_utf16().collect();
    let nested_no_match: Vec<u16> = format!("{}b", "a".repeat(256)).encode_utf16().collect();
    let backref_input: Vec<u16> = "a".repeat(2_000).encode_utf16().collect();
    let counted_input: Vec<u16> = "a".repeat(200).encode_utf16().collect();

    vec![
        Workload {
            name: "space_negative_bmp_bmp_units",
            pattern: r"\s",
            flags: "",
            input: no_space_bmp,
            iterations: 1,
        },
        Workload {
            name: "space_negative_unicode",
            pattern: r"\s",
            flags: "u",
            input: no_space_unicode,
            iterations: 1,
        },
        Workload {
            name: "property_class_anchored",
            pattern: r"^\p{Alphabetic}+$",
            flags: "u",
            input: letter_run,
            iterations: 4,
        },
        Workload {
            name: "nested_quantifier_no_match",
            pattern: r"^(?:a+)+$",
            flags: "",
            input: nested_no_match,
            iterations: 4,
        },
        Workload {
            name: "backref_anchored_match",
            pattern: r"^(a+)\1$",
            flags: "",
            input: backref_input,
            iterations: 4,
        },
        Workload {
            name: "counted_repeat_unanchored",
            pattern: r"^(?:a){20,40}$",
            flags: "",
            input: counted_input,
            iterations: 8,
        },
    ]
}
