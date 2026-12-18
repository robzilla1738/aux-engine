//! One-shot probe harness (kept as a diagnostic, not a gate): it prints the
//! region plan and per-tier completion counts for the callback-exception
//! differential in `multi_region_differential`.

#![allow(clippy::print_stdout)]

use ae_jit::tier3::{eval_tier3_programs_report, tier3_regions};
use ae_jit::{Tier1Options, eval_tier1_programs_report, tier1_returns};
use ae_js_vm::Realm;

#[test]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    let source = "var log = [];
        function callbackfn(val, idx) {
            log.push(idx);
            if (idx === 2) throw new RangeError('boom:' + log.join('-'));
            return val + 1;
        }
        [10, 20, 30, 40].map(callbackfn);
    ";
    let (programs, _) = tier1_returns(source)?;
    let run = eval_tier1_programs_report(
        programs,
        &mut Realm::new()?,
        source,
        Tier1Options::default(),
    );
    println!("tier1 completed {}", run.completed);
    let (programs, _) = tier3_regions(source)?;
    let run = eval_tier3_programs_report(
        programs,
        &mut Realm::new()?,
        source,
        Tier1Options::default(),
    );
    println!("tier3 completed {}", run.completed);
    for region in &run.regions {
        println!(
            "region f{} {}..{} entries {} completed {}",
            region.linked_function,
            region.start_pc,
            region.return_pc,
            region.entries,
            region.completed
        );
    }
    Ok(())
}
