//! Scratch probe: plans, refusals and bailouts for one source.
#![allow(clippy::print_stdout, clippy::cast_possible_truncation)]

use ae_jit::{Tier1Options, eval_tier1_programs_report, tier2_regions};
use ae_js_vm::Realm;

#[test]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = std::env::var("CASE")
        .unwrap_or_else(|_| "language/expressions/less-than/bigint-and-bigint.js".to_owned());
    let mut source = String::new();
    for helper in ["harness/assert.js", "harness/propertyHelper.js"] {
        source.push_str(&std::fs::read_to_string(
            root.join(".corpora/test262").join(helper),
        )?);
        source.push('\n');
    }
    if std::env::var("STRICT").is_ok() {
        source.push_str("'use strict';\n");
    }
    source.push_str(&std::fs::read_to_string(
        root.join(".corpora/test262/test").join(&path),
    )?);
    let script = ae_js_syntax::parse_script(&source)?;
    let program = ae_js_bytecode::compile_script(&script)?;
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
        if let Some(func) = program.functions.get(region.function as usize) {
            for (pc, op) in func.ops.iter().enumerate() {
                if (pc as u32) >= region.start_pc && (pc as u32) < region.return_pc {
                    println!("   {pc}: {op:?}");
                }
            }
        }
    }
    for refusal in &refusals {
        println!("REFUSED f{}: {}", refusal.function, refusal.reason);
    }
    let run =
        eval_tier1_programs_report(plans, &mut Realm::new()?, &source, Tier1Options::default());
    println!("completed {}", run.completed);
    for bail in &run.bailouts {
        println!("BAIL f{} pc {} {}", bail.function, bail.pc, bail.reason);
    }
    Ok(())
}
