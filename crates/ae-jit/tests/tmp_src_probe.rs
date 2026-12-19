//! Scratch probe on a literal source.
#![allow(clippy::print_stdout, clippy::cast_possible_truncation)]

use ae_jit::{Tier1Options, eval_tier1_programs_report, tier2_regions};
use ae_js_vm::Realm;

#[test]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    let source = std::env::var("SRC")
        .unwrap_or_else(|_| "function f(x) { return -x; } String(f(1n))".to_owned());
    let (plans, refusals) = tier2_regions(&source)?;
    for plan in &plans {
        let region = plan.plan();
        println!(
            "PLAN f{} {}..{} ret {} result {:?} guards {:?}",
            region.function,
            region.start_pc,
            region.return_pc,
            region.return_register,
            region.result,
            region.guards
        );
    }
    for refusal in &refusals {
        println!("REFUSED f{}: {}", refusal.function, refusal.reason);
    }
    let run =
        eval_tier1_programs_report(plans, &mut Realm::new()?, &source, Tier1Options::default());
    println!(
        "completed {} value {:?}",
        run.completed,
        run.outcome.as_ref().map(|o| o.value.clone())
    );
    for bail in &run.bailouts {
        println!("BAIL f{} pc {} {}", bail.function, bail.pc, bail.reason);
    }
    Ok(())
}
