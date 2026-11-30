//! Transparent `FastPath` microbenchmark used for regression evidence.
//!
//! This is intentionally not a criterion benchmark and does not claim broad web workload
//! coverage. It measures one positive eligible fragment shape against direct full-fragment
//! parsing and prints enough methodology metadata for the comparison to be reproduced.

use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Write as _;
use std::time::Instant;

use ae_html::{HtmlFastPathParser, Namespace, parse_fragment};

fn workload() -> String {
    let unit = "<div class=card><span title='Alpha &amp; Omega'>alpha</span> \
                <b>bold<br></b><i>italic</i></div><!--tail-->";
    unit.repeat(100)
}

fn main() -> Result<(), String> {
    let input = workload();
    let iterations = 500usize;

    let start = Instant::now();
    let mut used = false;
    for _ in 0..iterations {
        let parsed =
            HtmlFastPathParser::parse_fragment(black_box(&input)).map_err(|e| e.to_string())?;
        used = parsed.used_fast_path;
        black_box(parsed.result.document.node_count());
    }
    let fast = start.elapsed();

    let start = Instant::now();
    for _ in 0..iterations {
        let parsed =
            parse_fragment(Namespace::Html, "div", black_box(&input)).map_err(|e| e.to_string())?;
        black_box(parsed.document.node_count());
    }
    let full = start.elapsed();

    if !used {
        return Err("benchmark input did not use fast path".into());
    }
    let mut out = String::new();
    writeln!(
        &mut out,
        "fastpath_bench bytes={} iterations={} fast={:?} full={:?} full_over_fast={:.2}x scope=single-positive-innerHTML-shaped-fragment",
        input.len(),
        iterations,
        fast,
        full,
        full.as_secs_f64() / fast.as_secs_f64()
    )
    .map_err(|e| e.to_string())?;
    std::io::stdout()
        .write_all(out.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}
